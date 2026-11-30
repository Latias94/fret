//! Run with `cargo run -p fret-wgpu --example embedded_3d_sandbox`.
//! Pass `--headless` to verify the same scene and input routing offscreen.

use std::{error::Error, sync::Arc};

use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, InputEvent, NavDirection, NodeId, NodeKind,
    NodeStyle, PointerButton, PointerEvents, PointerId, Ray3, UiAction, UiTree, WorldUiHit,
    WorldUiQuad,
    input::{CueTrigger, HapticKind, PointerPhase, UiCue},
    layout::{Direction, EdgeInsets, LayoutPass, Length, Position, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    ray_plane_to_ui_point,
    text::{Blob, GenericFamily, TextLayoutCache, TextStyle},
};
use fret_data::{
    DataStore, PathId, UiValue,
    i18n::{L10nRequest, Localizer},
    parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint},
};
use fret_render::{Color, Corners, DrawList, MaterialId, TextureId, UiSurface};
use fret_wgpu::{
    AlphaMode, ColorTransfer, ExternalTextureDesc, FrameStats, MaterialDesc, PassTargetKey,
    UiPassState, WgpuUiRenderer, renderer::QUAD_SHADER_PRELUDE,
};
use glam::{Mat4, Vec3, camera::rh::proj::directx::perspective, vec3};
use wgpu::util::DeviceExt;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SCENE_SIZE: [u32; 2] = [320, 200];
const VIEWPORT: TextureId = TextureId(1);
const HUD_ATLAS: TextureId = TextureId(2);
const TOGGLE: ActionId = ActionId(1);
const PANEL_SIZE: [f32; 2] = [250.0, 135.0];
const PIXELS_PER_UNIT: f32 = 145.0;
const CLEAR_CUBE: Vec3 = vec3(-1.30, -0.25, -5.10);
const COOLDOWN: f32 = 2.5;
const BURST: f32 = 0.65;
const PARTICLES: u32 = 48;
const HUD_SOURCE: &str = "sandbox_hud.fret";
const GLOW_SHADER: &str = "hud_glow.wgsl";
const PARTICLE_SHADER: &str = "hud_particles.wgsl";
const HEBREW_FONT: &str = "NotoSansHebrew.ttf";
const ACCENT: Color = Color::from_linear(0.12, 0.80, 0.67, 1.0);
const SURFACE: Color = Color::from_linear(0.026, 0.044, 0.078, 1.0);
const TITLE: Color = Color::from_linear(0.92, 0.96, 1.0, 1.0);
const BACKGROUND: wgpu::Color = wgpu::Color {
    r: 0.011,
    g: 0.018,
    b: 0.037,
    a: 1.0,
};

struct Assets {
    hud: String,
    glow: String,
    particles: String,
    hebrew: Vec<u8>,
}

struct Layer {
    tree: UiTree,
    root: NodeId,
    text: TextLayoutCache,
    paint_cache: PaintCache,
    list: DrawList,
    pass: UiPassState,
}

impl Layer {
    fn new(renderer: &WgpuUiRenderer, tree: UiTree, root: NodeId) -> Self {
        let mut text = TextLayoutCache::new();
        let fonts = text.font_collection_mut();
        let families = fonts.register_fonts(Blob::new(Arc::new(ttf_noto_sans::REGULAR)), None);
        fonts.set_generic_families(
            GenericFamily::SansSerif,
            families.into_iter().map(|(id, _)| id),
        );
        Self {
            tree,
            root,
            text,
            paint_cache: PaintCache::new(),
            list: DrawList::new(),
            pass: renderer.create_pass_state(),
        }
    }

    fn extract(&mut self, surface: UiSurface) {
        let scale = surface.scale_factor();
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new(surface.logical_size().into()))
                .with_text(&mut self.text, scale),
        );
        extract_draw_list(
            &self.tree,
            self.root,
            &mut self.text,
            &mut self.paint_cache,
            scale,
            &mut self.list,
        );
        self.tree.clear_dirty();
    }

    fn prepare(
        &mut self,
        renderer: &mut WgpuUiRenderer,
        queue: &wgpu::Queue,
        target: PassTargetKey,
        surface: UiSurface,
    ) -> FrameStats {
        renderer
            .prepare_with_resolver(
                &mut self.pass,
                queue,
                &self.list,
                target,
                surface,
                &self.text,
            )
            .expect("prepare UI layer")
    }

    fn click(&mut self, pointer: PointerId, point: [f32; 2]) -> bool {
        let down = PointerPhase::Down(PointerButton::Primary).at(pointer, point);
        let up = PointerPhase::Up(PointerButton::Primary).at(pointer, point);
        let press = self.tree.dispatch(self.root, down, Default::default());
        let release = self.tree.dispatch(self.root, up, Default::default());
        press.consumed || release.consumed
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Locale {
    English,
    Hebrew,
}

impl Localizer for Locale {
    fn revision(&self) -> u64 {
        u64::from(*self == Self::Hebrew)
    }

    fn locale(&self) -> &str {
        match self {
            Self::English => "en",
            Self::Hebrew => "he",
        }
    }

    fn direction(&self) -> Direction {
        match self {
            Self::English => Direction::Ltr,
            Self::Hebrew => Direction::Rtl,
        }
    }

    fn format(&self, request: &L10nRequest<'_>, out: &mut String) -> bool {
        let cooling = request
            .args()
            .any(|(name, value)| name == "cooling" && *value == UiValue::Bool(true));
        let (en, he) = match request.key {
            "hud.title" => ("Flight systems", "מערכות טיסה"),
            "hud.status" if cooling => ("Recharging", "בטעינה"),
            "hud.status" => ("Pulse ready", "הפעימה מוכנה"),
            "hud.pulse" => ("Emit pulse", "שגר פעימה"),
            "hud.theme" => ("Change theme", "שנה ערכת צבעים"),
            "hud.locale" => ("עברית", "English"),
            "hud.cover" => ("Move occluder", "הזז מחסום"),
            "hud.input" => ("D-pad + A  /  Arrows + Enter", "חצים לבחירה ולחצן אישור"),
            "hud.preview" => ("Scene viewport", "תצוגת הסצנה"),
            _ => return false,
        };
        out.push_str(if *self == Self::Hebrew { he } else { en });
        true
    }
}

#[derive(Clone, Copy)]
enum Pad {
    Move(NavDirection),
    Confirm,
}

struct Hud {
    layer: Layer,
    store: DataStore,
    mounted: MountedBlueprint,
    cooldown_node: NodeId,
    particle_node: NodeId,
    #[cfg(not(target_arch = "wasm32"))]
    particle_material: MaterialId,
    cooling_path: PathId,
    accent_path: PathId,
    cooldown: f32,
    burst_age: f32,
    warm: bool,
    locale: Locale,
    last_cue: Option<UiCue>,
}

impl Hud {
    fn new(
        renderer: &WgpuUiRenderer,
        assets: Assets,
        [glow, particles]: [MaterialId; 2],
    ) -> Result<Self> {
        let mut store = DataStore::new();
        let mut tree = UiTree::new();
        tree.set_cue_capacity(64);
        for (name, value) in [
            ("hud.atlas", UiValue::Texture(HUD_ATLAS)),
            ("hud.card_uv", UiValue::Vec4([0.0, 0.0, 0.5, 1.0])),
            ("hud.preview_uv", UiValue::Vec4([0.5, 0.0, 1.0, 1.0])),
            ("hud.insets", UiValue::Vec4([7.0; 4])),
            ("hud.viewport", UiValue::Texture(VIEWPORT)),
        ] {
            let path = store.path(name);
            let _ = store.set(path, value);
        }
        for (uri, id) in [(GLOW_SHADER, glow), (PARTICLE_SHADER, particles)] {
            let path = store.path(&format!("$asset::{uri}"));
            let _ = store.set(path, UiValue::I64(i64::from(id.0)));
        }
        let cooling_path = store.path("hud.cooling");
        let _ = store.set(cooling_path, UiValue::Bool(false));
        let locale = Locale::English;
        store.set_localizer(Some(Box::new(locale)));
        let blueprint =
            parse_blueprint(&assets.hud).map_err(|error| format!("{HUD_SOURCE} ({error})"))?;
        let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "SandboxHud", None)?;
        let root = mounted.root();
        tree.node_mut(root).and_then(|mut node| {
            node.edit_style(|style| style.pointer_events = PointerEvents::BoxNone)
        })?;
        let mut layer = Layer::new(renderer, tree, root);
        let hebrew = Blob::new(Arc::new(assets.hebrew));
        if layer
            .text
            .font_collection_mut()
            .register_fonts(hebrew, None)
            .is_empty()
        {
            return Err(format!("{HEBREW_FONT} has no readable font faces").into());
        }
        Ok(Self {
            cooldown_node: find_node(&layer.tree, root, "cooldown")
                .ok_or("missing cooldown node")?,
            particle_node: find_node(&layer.tree, root, "particles")
                .ok_or("missing particles node")?,
            accent_path: store
                .find_path(&mounted.namespace().qualify("$accent"))
                .ok_or("missing accent token")?,
            layer,
            store,
            mounted,
            #[cfg(not(target_arch = "wasm32"))]
            particle_material: particles,
            cooling_path,
            cooldown: 0.0,
            burst_age: BURST,
            warm: false,
            locale,
            last_cue: None,
        })
    }

    fn toggle_theme(&mut self) {
        self.warm = !self.warm;
        let themes = self.warm.then_some("amber".into());
        self.mounted
            .set_themes(&mut self.layer.tree, &mut self.store, themes)
            .expect("apply sandbox theme");
    }

    fn toggle_locale(&mut self) {
        self.locale = match self.locale {
            Locale::English => Locale::Hebrew,
            Locale::Hebrew => Locale::English,
        };
        self.store.set_localizer(Some(Box::new(self.locale)));
    }

    fn extract(&mut self, surface: UiSurface, dt: f32) {
        self.cooldown = (self.cooldown - dt).max(0.0);
        self.burst_age = (self.burst_age + dt).min(BURST);
        let _ = self
            .store
            .set(self.cooling_path, UiValue::Bool(self.cooldown > 0.0));
        self.mounted
            .flush(&mut self.layer.tree, &mut self.store)
            .expect("flush sandbox HUD");
        let ready = 1.0 - self.cooldown / COOLDOWN;
        let accent = match self.store.get(self.accent_path) {
            Some(UiValue::Color(color)) => *color,
            _ => ACCENT,
        };
        let mut particle_params = [[0.0; 4], accent.to_array()];
        particle_params[0][0] = self.burst_age / BURST;
        let tree = &mut self.layer.tree;
        tree.node_mut(self.cooldown_node)
            .and_then(|mut node| node.set_material_parameters(Some(&ready.to_ne_bytes())))
            .expect("cooldown payload");
        tree.node_mut(self.particle_node)
            .and_then(|mut node| {
                node.set_material_parameters(Some(bytemuck::bytes_of(&particle_params)))
            })
            .expect("particle payload");
        tree.node_mut(self.particle_node)
            .and_then(|mut node| {
                node.set_custom_vertex_count(if self.burst_age < BURST {
                    6 * PARTICLES
                } else {
                    0
                })
            })
            .expect("particle geometry");
        self.layer.extract(surface);
    }
}

fn find_node(tree: &UiTree, root: NodeId, key: &str) -> Option<NodeId> {
    if tree.key(root) == Some(key) {
        return Some(root);
    }
    tree.children(root)
        .iter()
        .find_map(|&child| find_node(tree, child, key))
}

fn fixed(width: f32, height: f32, left: f32, top: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.position = Position::Absolute;
        style.inset = EdgeInsets {
            left: Some(Length::Px(left)),
            top: Length::Px(top),
            ..Default::default()
        };
    })
}

fn child(tree: &mut UiTree, parent: NodeId, kind: NodeKind, style: NodeStyle) -> NodeId {
    let id = tree.spawn(kind, style);
    tree.append_child(parent, id).unwrap();
    id
}

fn label(
    tree: &mut UiTree,
    parent: NodeId,
    text: &str,
    mut style: NodeStyle,
    size: f32,
    color: Color,
) -> NodeId {
    style.text_color = color;
    let id = child(tree, parent, NodeKind::Text(text.into()), style);
    tree.node_mut(id)
        .and_then(|mut node| {
            node.set_text_style(Some(TextStyle::default().with(|style| {
                style.font_size = Length::Px(size);
                style.wrap = false;
            })))
        })
        .unwrap();
    id
}

fn panel(renderer: &WgpuUiRenderer) -> (Layer, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(PANEL_SIZE[0], PANEL_SIZE[1], 0.0, 0.0).with(|style| {
            style.background = SURFACE;
            style.border_color = ACCENT;
            style.border_width = 1.0;
            style.corners = Corners::all(12.0);
        }),
    );
    label(
        &mut tree,
        root,
        "World space",
        fixed(210.0, 30.0, 18.0, 15.0),
        23.0,
        TITLE,
    );
    let button = label(
        &mut tree,
        root,
        "Pause rotation",
        fixed(214.0, 48.0, 18.0, 68.0).with(|style| {
            style.background = ACCENT;
            style.corners = Corners::all(6.0);
            style.padding = EdgeInsets::all(Length::Px(11.0));
            style.focusable = true;
        }),
        17.0,
        SURFACE,
    );
    tree.set_click_action(button, Some(TOGGLE));
    (Layer::new(renderer, tree, root), button)
}

fn texture(
    device: &wgpu::Device,
    [width, height]: [u32; 2],
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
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
        usage,
        view_formats: &[],
    })
}

fn depth_view(device: &wgpu::Device, size: [u32; 2]) -> wgpu::TextureView {
    texture(device, size, DEPTH, wgpu::TextureUsages::RENDER_ATTACHMENT)
        .create_view(&Default::default())
}

fn hud_atlas(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::TextureView {
    // Two 32-pixel tiles. The beveled frame fits inside each seven-pixel slice.
    let mut pixels = Vec::with_capacity(64 * 32 * 4);
    for y in 0_i32..32 {
        for x in 0_i32..64 {
            let u = x % 32;
            let dx = u.min(31 - u);
            let dy = y.min(31 - y);
            let edge = dx.min(dy).min(dx + dy - 5);
            let shade = match edge {
                ..0 => 0,
                0 => 153,
                1 => 235,
                2 => 119,
                3 => 190,
                4 => 100,
                _ if x < 32 => 60,
                _ => 48,
            };
            pixels.extend_from_slice(&[shade, shade, shade, if edge < 0 { 0 } else { 255 }]);
        }
    }
    let atlas = texture(
        device,
        [64, 32],
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    queue.write_texture(
        atlas.as_image_copy(),
        &pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(64 * 4),
            rows_per_image: None,
        },
        atlas.size(),
    );
    atlas.create_view(&Default::default())
}

fn sampled(view: wgpu::TextureView) -> ExternalTextureDesc {
    ExternalTextureDesc::new(
        view,
        ColorTransfer::Linear,
        AlphaMode::Straight,
        fret_wgpu::TextureSamplerDesc::LINEAR,
    )
}

fn register_effect(
    device: &wgpu::Device,
    renderer: &mut WgpuUiRenderer,
    target: PassTargetKey,
    name: &str,
    source: &str,
    storage: Option<&wgpu::BindGroupLayout>,
) -> MaterialId {
    let frame = renderer.material_layout();
    let layouts = [Some(frame), storage];
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(name),
        bind_group_layouts: &layouts[..1 + usize::from(storage.is_some())],
        immediate_size: 0,
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(name),
        source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{source}").into()),
    });
    let (topology, blend) = if storage.is_some() {
        (
            wgpu::PrimitiveTopology::TriangleList,
            wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
            },
        )
    } else {
        (
            wgpu::PrimitiveTopology::TriangleStrip,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        )
    };
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(name),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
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
    });
    renderer.register_material(
        name,
        MaterialDesc {
            target,
            pipeline,
            shader_clipped: true,
            batchable: storage.is_none(),
            extra_layouts: [storage, None, None],
        },
    )
}

fn hud_materials(
    device: &wgpu::Device,
    renderer: &mut WgpuUiRenderer,
    target: PassTargetKey,
    assets: &Assets,
) -> [MaterialId; 2] {
    let glow = register_effect(
        device,
        renderer,
        target,
        "@sandbox/cooldown",
        &assets.glow,
        None,
    );
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Sandbox particle storage"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let particles = register_effect(
        device,
        renderer,
        target,
        "@sandbox/particles",
        &assets.particles,
        Some(&layout),
    );
    let records: [[f32; 4]; PARTICLES as usize] = std::array::from_fn(|i| {
        let angle = i as f32 * std::f32::consts::TAU / PARTICLES as f32;
        let (sin, cos) = angle.sin_cos();
        [
            cos,
            sin,
            15.0 + (i * 13 % 17) as f32,
            1.8 + (i % 5) as f32 * 0.45,
        ]
    });
    let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("Sandbox particle directions and radii"),
        contents: bytemuck::cast_slice(&records),
        usage: wgpu::BufferUsages::STORAGE,
    });
    let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Sandbox particles"),
        layout: &layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    });
    assert!(renderer.set_material_bind_group(particles, target, 1, binding));
    [glow, particles]
}

fn camera([width, height]: [u32; 2]) -> Mat4 {
    perspective(48_f32.to_radians(), width as f32 / height as f32, 0.1, 50.0)
}

fn cube_model(position: Vec3, angle: f32) -> Mat4 {
    Mat4::from_scale_rotation_translation(
        Vec3::splat(0.72),
        glam::Quat::from_rotation_y(angle) * glam::Quat::from_rotation_x(angle * 0.5 + 0.35),
        position,
    )
}

fn cube_hit(ray: Ray3, model: Mat4) -> Option<f32> {
    // The inverse keeps the ray parameter in world-distance units and matches the rendered cube.
    let inverse = model.inverse();
    let origin = inverse
        .transform_point3(Vec3::from_array(ray.origin))
        .to_array();
    let direction = inverse
        .transform_vector3(Vec3::from_array(ray.dir))
        .to_array();
    let (mut near, mut far) = (0.0_f32, f32::INFINITY);
    for (o, d) in origin.into_iter().zip(direction) {
        if d.abs() <= 1e-6 {
            if !(-1.0..=1.0).contains(&o) {
                return None;
            }
        } else {
            let a = (-1.0 - o) / d;
            let b = (1.0 - o) / d;
            near = near.max(a.min(b));
            far = far.min(a.max(b));
        }
    }
    (near <= far).then_some(near)
}

struct Cube {
    pipeline: wgpu::RenderPipeline,
    uniforms: [(wgpu::Buffer, wgpu::BindGroup); 2],
}

impl Cube {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Sandbox cube"),
            source: wgpu::ShaderSource::Wgsl(CUBE_SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Sandbox cube"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        let uniforms = std::array::from_fn(|_| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            (buffer, binding)
        });
        Self { pipeline, uniforms }
    }

    fn update(&self, queue: &wgpu::Queue, index: usize, projection: Mat4, model: Mat4) {
        queue.write_buffer(
            &self.uniforms[index].0,
            0,
            bytemuck::bytes_of(&(projection * model).to_cols_array()),
        );
    }

    fn render(&self, pass: &mut wgpu::RenderPass<'_>, index: usize) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.uniforms[index].1, &[]);
        pass.draw(0..36, 0..1);
    }
}

struct Sandbox {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
    format: wgpu::TextureFormat,
    hud: Hud,
    panel: Layer,
    button: NodeId,
    cube: Cube,
    scene_view: wgpu::TextureView,
    scene_depth: wgpu::TextureView,
    depth: wgpu::TextureView,
    size: [u32; 2],
    scale: f32,
    model: Mat4,
    cube_pose: Mat4,
    angle: f32,
    paused: bool,
    cover_panel: bool,
}

fn surface_extent(device: &wgpu::Device, size: [u32; 2]) -> [u32; 2] {
    let limit = device.limits().max_texture_dimension_2d;
    size.map(|side| side.clamp(1, limit))
}

impl Sandbox {
    fn new(
        adapter: &wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        format: wgpu::TextureFormat,
        size: [u32; 2],
        scale: f32,
        assets: Assets,
    ) -> Result<Self> {
        let scene_view = texture(
            &device,
            SCENE_SIZE,
            format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        )
        .create_view(&Default::default());
        let mut renderer = WgpuUiRenderer::new(&device, adapter)?;
        renderer.register_external_texture(VIEWPORT, sampled(scene_view.clone()));
        renderer.register_external_texture(HUD_ATLAS, sampled(hud_atlas(&device, &queue)));
        let target = PassTargetKey::new(format);
        let materials = hud_materials(&device, &mut renderer, target, &assets);
        let mut hud = Hud::new(&renderer, assets, materials)?;
        let (mut panel, button) = panel(&renderer);
        if !format.is_srgb() {
            hud.layer.pass.set_target_encoding(ColorTransfer::Srgb);
            panel.pass.set_target_encoding(ColorTransfer::Srgb);
        }
        Ok(Self {
            scene_depth: depth_view(&device, SCENE_SIZE),
            depth: depth_view(&device, size),
            cube: Cube::new(&device, format),
            device,
            queue,
            renderer,
            format,
            hud,
            panel,
            button,
            scene_view,
            size,
            scale,
            model: Mat4::from_translation(vec3(1.05, 0.30, -3.75)) * Mat4::from_rotation_y(-0.18),
            cube_pose: cube_model(CLEAR_CUBE, 0.0),
            angle: 0.0,
            paused: false,
            cover_panel: false,
        })
    }

    fn resize(&mut self, size: [u32; 2], scale: f32) {
        if self.size != size {
            self.depth = depth_view(&self.device, size);
            self.size = size;
        }
        self.scale = scale;
    }

    fn logical_size(&self) -> [f32; 2] {
        self.size.map(|n| n as f32 / self.scale)
    }

    fn screen_ray(&self, x: f32, y: f32) -> Ray3 {
        let [width, height] = self.size.map(|n| n as f32);
        let ndc = vec3(2.0 * x / width - 1.0, 1.0 - 2.0 * y / height, 1.0);
        Ray3 {
            origin: [0.0; 3],
            dir: camera(self.size)
                .inverse()
                .project_point3(ndc)
                .normalize()
                .to_array(),
        }
    }

    fn panel_hit(&self, ray: Ray3) -> Option<WorldUiHit> {
        let quad = WorldUiQuad {
            origin: self.model.transform_point3(Vec3::ZERO).to_array(),
            right: self.model.transform_vector3(Vec3::X).to_array(),
            down: self.model.transform_vector3(Vec3::NEG_Y).to_array(),
            width_px: PANEL_SIZE[0],
            height_px: PANEL_SIZE[1],
            pixels_per_unit: PIXELS_PER_UNIT,
        };
        let hit = ray_plane_to_ui_point(ray, quad)?;
        (hit.front_facing && cube_hit(ray, self.cube_pose).is_none_or(|depth| hit.distance < depth))
            .then_some(hit)
    }

    fn click(&mut self, x: f32, y: f32) -> bool {
        if !(0.0..self.size[0] as f32).contains(&x) || !(0.0..self.size[1] as f32).contains(&y) {
            return false;
        }
        if self
            .hud
            .layer
            .click(PointerId::Mouse, [x / self.scale, y / self.scale])
        {
            self.drain_hud_input();
            return true;
        }
        let Some(hit) = self.panel_hit(self.screen_ray(x, y)) else {
            return false;
        };
        let consumed = self.panel.click(PointerId::Ray(0), [hit.x, hit.y]);
        let triggered = self.panel.tree.drain_actions().any(|action| {
            matches!(
                action,
                UiAction::Trigger {
                    action: TOGGLE,
                    source_kind: ChangeSource::Ray3D,
                    ..
                }
            )
        });
        if triggered {
            self.paused = !self.paused;
            let text = if self.paused {
                "Resume rotation"
            } else {
                "Pause rotation"
            };
            self.panel
                .tree
                .node_mut(self.button)
                .and_then(|mut node| node.set_text(text))
                .unwrap();
            let color = if self.paused {
                Color::from_linear(0.95, 0.53, 0.24, 1.0)
            } else {
                ACCENT
            };
            self.panel
                .tree
                .node_mut(self.button)
                .and_then(|mut node| node.set_background(color))
                .unwrap();
        }
        consumed
    }

    fn pad(&mut self, input: Pad, device: ActiveInputDevice) -> bool {
        let event = match input {
            Pad::Move(direction) => InputEvent::Navigate {
                seat: fret_core::SeatId::PRIMARY,
                direction,
                device,
            },
            Pad::Confirm => InputEvent::Confirm {
                seat: fret_core::SeatId::PRIMARY,
                device,
            },
        };
        let layer = &mut self.hud.layer;
        let consumed = layer
            .tree
            .dispatch(layer.root, event, Default::default())
            .consumed;
        self.drain_hud_input();
        consumed
    }

    fn drain_hud_input(&mut self) {
        let hud = &mut self.hud;
        for action in hud.store.drain_actions(&mut hud.layer.tree) {
            let UiAction::Trigger { action, .. } = action else {
                continue;
            };
            match hud.store.action_interner().resolve(action) {
                Some("sandbox.pulse") if hud.cooldown == 0.0 => hud.cooldown = COOLDOWN,
                Some("sandbox.theme") => hud.toggle_theme(),
                Some("sandbox.locale") => hud.toggle_locale(),
                Some("sandbox.cover") => self.cover_panel = !self.cover_panel,
                _ => {}
            }
        }
        for cue in hud.layer.tree.drain_cues() {
            if cue.trigger == CueTrigger::Click {
                hud.burst_age = 0.0;
            }
            hud.last_cue = Some(cue);
        }
    }

    fn take_rumble(&mut self) -> bool {
        self.hud.last_cue.take().is_some_and(|cue| {
            cue.source_kind == ChangeSource::Gamepad && cue.haptic != HapticKind::None
        })
    }

    fn present(&mut self, frame: wgpu::SurfaceTexture, dt: f32) {
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.format),
            ..Default::default()
        });
        self.draw(&view, dt);
        self.queue.present(frame);
    }

    fn draw(&mut self, output: &wgpu::TextureView, dt: f32) -> [FrameStats; 2] {
        if !self.paused {
            self.angle += dt;
        }
        let projection = camera(self.size);
        let [width, height] = self.logical_size();
        let screen = UiSurface::ScreenOverlay {
            width,
            height,
            scale_factor: self.scale,
        };
        let world = UiSurface::WorldSpace3D {
            width: PANEL_SIZE[0],
            height: PANEL_SIZE[1],
            pixels_per_unit: PIXELS_PER_UNIT,
            raster_scale: 1.0,
            model_matrix: self.model.to_cols_array_2d(),
        };
        let target = PassTargetKey::new(self.format);
        self.hud.extract(screen, dt);
        self.panel.extract(world);
        let overlay = self
            .hud
            .layer
            .prepare(&mut self.renderer, &self.queue, target, screen);
        let panel = self.panel.prepare(
            &mut self.renderer,
            &self.queue,
            PassTargetKey::new(self.format).with_depth_format(DEPTH),
            world,
        );
        self.cube.update(
            &self.queue,
            0,
            camera(SCENE_SIZE),
            cube_model(vec3(0.0, 0.0, -4.6), self.angle),
        );
        let position = if self.cover_panel {
            self.model.transform_point3(vec3(0.23, -0.18, 0.0)) * 0.76
        } else {
            CLEAR_CUBE
        };
        self.cube_pose = cube_model(position, self.angle);
        self.cube.update(&self.queue, 1, projection, self.cube_pose);

        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = render_pass(
                &mut encoder,
                &self.scene_view,
                Some(&self.scene_depth),
                wgpu::LoadOp::Clear(BACKGROUND),
            );
            self.cube.render(&mut pass, 0);
        }
        {
            let mut pass = render_pass(
                &mut encoder,
                output,
                Some(&self.depth),
                wgpu::LoadOp::Clear(BACKGROUND),
            );
            self.cube.render(&mut pass, 1);
            self.renderer
                .render_with_projection(
                    &self.panel.pass,
                    &mut fret_wgpu::UiRenderPass::new(&mut pass, self.size),
                    projection.to_cols_array_2d(),
                )
                .expect("render world panel");
        }
        {
            let mut pass = render_pass(&mut encoder, output, None, wgpu::LoadOp::Load);
            self.renderer
                .render_screen(
                    &self.hud.layer.pass,
                    &mut fret_wgpu::UiRenderPass::new(&mut pass, self.size),
                )
                .expect("screen overlay pass");
        }
        self.queue.submit([encoder.finish()]);
        [overlay, panel]
    }
}

fn render_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    depth: Option<&wgpu::TextureView>,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: depth.map(|view| wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(1.0),
                store: wgpu::StoreOp::Discard,
            }),
            stencil_ops: None,
        }),
        ..Default::default()
    })
}

const CUBE_SHADER: &str = r"
@group(0) @binding(0) var<uniform> mvp: mat4x4<f32>;
const POINTS: array<vec3<f32>, 8> = array(
    vec3<f32>(-1,-1,-1), vec3<f32>(1,-1,-1), vec3<f32>(1,1,-1), vec3<f32>(-1,1,-1),
    vec3<f32>(-1,-1,1), vec3<f32>(1,-1,1), vec3<f32>(1,1,1), vec3<f32>(-1,1,1));
const TRIANGLES: array<u32, 36> = array(
    0u,2u,1u,0u,3u,2u, 4u,5u,6u,4u,6u,7u, 0u,4u,7u,0u,7u,3u,
    1u,2u,6u,1u,6u,5u, 3u,7u,6u,3u,6u,2u, 0u,1u,5u,0u,5u,4u);
const PALETTE: array<vec3<f32>, 6> = array(
    vec3<f32>(0.05,0.18,0.36), vec3<f32>(0.11,0.50,0.98), vec3<f32>(0.08,0.72,0.66),
    vec3<f32>(0.05,0.33,0.58), vec3<f32>(0.50,0.80,1), vec3<f32>(0.08,0.12,0.30));
struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec3<f32>,
}
@vertex fn vs(@builtin(vertex_index) i: u32) -> Vertex {
    let position = POINTS[TRIANGLES[i]];
    let color = PALETTE[i / 6u] * (0.8 + 0.2 * (position.y * 0.5 + 0.5));
    return Vertex(mvp * vec4<f32>(position, 1), color);
}
@fragment fn fs(input: Vertex) -> @location(0) vec4<f32> { return vec4<f32>(input.color, 1); }
";

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::{
        fs,
        path::{Path, PathBuf},
        time::Instant,
    };

    use super::*;
    use fret_core::PseudoState;
    use fret_render::{DrawCmd, Rect};
    use winit::application::ApplicationHandler;
    use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
    use winit::event::{ElementState, MouseButton, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::keyboard::{Key, NamedKey};
    use winit::window::{Window, WindowId};

    struct Windowed {
        window: Arc<Window>,
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        sandbox: Sandbox,
        cursor: PhysicalPosition<f64>,
        clock: Instant,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        gamepads: Option<gilrs::Gilrs>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        rumble: Option<gilrs::ff::Effect>,
    }

    struct App {
        state: Option<Windowed>,
        assets: Option<Assets>,
    }

    impl ApplicationHandler for App {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.state.is_some() {
                return;
            }
            let window = Arc::new(
                event_loop
                    .create_window(
                        Window::default_attributes()
                            .with_title("Fret · Embedded 3D sandbox")
                            .with_inner_size(LogicalSize::new(960.0, 600.0))
                            .with_min_inner_size(LogicalSize::new(820.0, 540.0)),
                    )
                    .expect("sandbox window"),
            );
            let instance = wgpu::Instance::default();
            let surface = instance
                .create_surface(window.clone())
                .expect("sandbox surface");
            let (adapter, device, queue) = gpu(&instance, Some(&surface));
            let PhysicalSize { width, height } = window.inner_size();
            let [width, height] = surface_extent(&device, [width, height]);
            let mut config = surface
                .get_default_config(&adapter, width, height)
                .expect("surface configuration");
            if let Some(format) = surface
                .get_capabilities(&adapter)
                .formats
                .into_iter()
                .find(wgpu::TextureFormat::is_srgb)
            {
                config.format = format;
            }
            surface.configure(&device, &config);
            let sandbox = Sandbox::new(
                &adapter,
                device,
                queue,
                config.format,
                [width, height],
                window.scale_factor() as f32,
                self.assets.take().expect("sandbox assets"),
            )
            .expect("initialize sandbox HUD");
            window.request_redraw();
            self.state = Some(Windowed {
                window,
                surface,
                config,
                sandbox,
                cursor: PhysicalPosition::default(),
                clock: Instant::now(),
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                gamepads: gilrs::Gilrs::new()
                    .inspect_err(|error| eprintln!("Gamepad initialization failed ({error})"))
                    .ok(),
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                rumble: None,
            });
        }

        fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            let Some(state) = self.state.as_mut().filter(|state| state.window.id() == id) else {
                return;
            };
            match event {
                WindowEvent::CloseRequested => event_loop.exit(),
                WindowEvent::Resized(size) => state.resize(size),
                WindowEvent::ScaleFactorChanged { .. } => state.resize(state.window.inner_size()),
                WindowEvent::CursorMoved { position, .. } => state.cursor = position,
                WindowEvent::MouseInput {
                    state: ElementState::Released,
                    button: MouseButton::Left,
                    ..
                } => {
                    state
                        .sandbox
                        .click(state.cursor.x as f32, state.cursor.y as f32);
                }
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed =>
                {
                    let input = match event.logical_key {
                        Key::Named(NamedKey::ArrowUp) => Pad::Move(NavDirection::Up),
                        Key::Named(NamedKey::ArrowDown) => Pad::Move(NavDirection::Down),
                        Key::Named(NamedKey::ArrowLeft) => Pad::Move(NavDirection::Left),
                        Key::Named(NamedKey::ArrowRight) => Pad::Move(NavDirection::Right),
                        Key::Named(NamedKey::Enter) if !event.repeat => Pad::Confirm,
                        Key::Named(NamedKey::Escape) => return event_loop.exit(),
                        _ => return,
                    };
                    state.sandbox.pad(input, ActiveInputDevice::Keyboard);
                }
                WindowEvent::RedrawRequested => {
                    state.redraw();
                    state.window.request_redraw();
                }
                _ => {}
            }
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        fn about_to_wait(&mut self, _: &ActiveEventLoop) {
            use gilrs::{Button, EventType};

            let Some(state) = self.state.as_mut() else {
                return;
            };
            let Some(gamepads) = state.gamepads.as_mut() else {
                return;
            };
            while let Some(event) = gamepads.next_event() {
                if !state.window.has_focus() {
                    continue;
                }
                let input = match event.event {
                    EventType::ButtonPressed(Button::DPadUp, _) => Pad::Move(NavDirection::Up),
                    EventType::ButtonPressed(Button::DPadDown, _) => Pad::Move(NavDirection::Down),
                    EventType::ButtonPressed(Button::DPadLeft, _) => Pad::Move(NavDirection::Left),
                    EventType::ButtonPressed(Button::DPadRight, _) => {
                        Pad::Move(NavDirection::Right)
                    }
                    EventType::ButtonPressed(Button::South, _) => Pad::Confirm,
                    _ => continue,
                };
                state.sandbox.pad(input, ActiveInputDevice::Gamepad);
                if state.sandbox.take_rumble() {
                    drop(state.rumble.take());
                    state.rumble = play_rumble(gamepads, event.id);
                }
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn play_rumble(gamepads: &mut gilrs::Gilrs, id: gilrs::GamepadId) -> Option<gilrs::ff::Effect> {
        use gilrs::ff::{BaseEffect, BaseEffectType, EffectBuilder, Repeat, Replay, Ticks};

        if !gamepads.connected_gamepad(id)?.is_ff_supported() {
            return None;
        }
        let duration = Ticks::from_ms(80);
        let effect = EffectBuilder::new()
            .add_effect(BaseEffect {
                kind: BaseEffectType::Strong { magnitude: 20_000 },
                scheduling: Replay {
                    play_for: duration,
                    ..Default::default()
                },
                envelope: Default::default(),
            })
            .gamepads(&[id])
            .repeat(Repeat::For(duration))
            .finish(gamepads)
            .ok()?;
        effect.play().ok()?;
        Some(effect)
    }

    impl Windowed {
        fn resize(&mut self, size: PhysicalSize<u32>) {
            if size.width == 0 || size.height == 0 {
                return;
            }
            let size @ [width, height] =
                surface_extent(&self.sandbox.device, [size.width, size.height]);
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.sandbox.device, &self.config);
            self.sandbox.resize(size, self.window.scale_factor() as f32);
        }

        fn redraw(&mut self) {
            let frame = match self.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame)
                | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    self.resize(self.window.inner_size());
                    return;
                }
                wgpu::CurrentSurfaceTexture::Validation => panic!("invalid sandbox surface"),
                _ => return,
            };
            let now = Instant::now();
            let dt = now.duration_since(self.clock).as_secs_f32().min(0.1);
            self.clock = now;
            self.window.pre_present_notify();
            self.sandbox.present(frame, dt);
        }
    }

    fn gpu(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: surface,
            ..Default::default()
        }))
        .expect("sandbox GPU adapter");
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
            .expect("sandbox GPU device");
        (adapter, device, queue)
    }

    fn capture(sandbox: &Sandbox, target: &wgpu::Texture) -> Vec<[u8; 4]> {
        let row = target.width() * 4;
        let buffer = sandbox.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * target.height()),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = sandbox.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            target.size(),
        );
        let submission = sandbox.queue.submit([encoder.finish()]);
        let (send, recv) = std::sync::mpsc::sync_channel(1);
        buffer.map_async(wgpu::MapMode::Read, .., move |r| send.send(r).unwrap());
        sandbox
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .unwrap();
        recv.recv().unwrap().unwrap();
        bytemuck::cast_slice(&buffer.get_mapped_range(..).unwrap()).to_vec()
    }

    fn headless(assets: Assets) {
        let (adapter, device, queue) = gpu(&wgpu::Instance::default(), None);
        let size = [960, 600];
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let target = texture(
            &device,
            size,
            format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let view = target.create_view(&Default::default());
        let mut sandbox = Sandbox::new(&adapter, device, queue, format, size, 1.0, assets)
            .expect("initialize sandbox HUD");
        let [hud, world] = sandbox.draw(&view, 0.0);
        assert_eq!(hud.external_textures, 1);
        assert_eq!(hud.sprite_instances, 2);
        assert_eq!(hud.custom_materials, 1);
        assert!(hud.glyph_instances > 20 && world.glyph_instances > 12);
        let before = capture(&sandbox, &target);
        let card = hud_bounds(&sandbox, "card");
        let sample_x = (card.x + card.width * 0.5) as u32;
        let sample = |pixels: &[[u8; 4]], x, y| pixels[(y * size[0] + x) as usize];
        let rim = sample(&before, sample_x, card.y as u32 + 1);
        let center = sample(&before, sample_x, card.y as u32 + 12);
        assert!(
            rim[2] > center[2].saturating_add(20),
            "nine-slice preserves the beveled atlas border"
        );

        sandbox.draw(&view, 0.8);
        let rotating = capture(&sandbox, &target);
        let preview = hud_bounds(&sandbox, "preview-image");
        assert!(
            changed_in(&before, &rotating, size[0], preview),
            "rotating cube changed the embedded viewport"
        );

        let [width, height] = size.map(|n| n as f32);
        let button = sandbox.panel.tree.bounds(sandbox.button).unwrap();
        let local = vec3(
            (button.x + button.width * 0.8 - PANEL_SIZE[0] * 0.5) / PIXELS_PER_UNIT,
            (PANEL_SIZE[1] * 0.5 - button.y - button.height * 0.5) / PIXELS_PER_UNIT,
            0.0,
        );
        let ndc = camera(size).project_point3(sandbox.model.transform_point3(local));
        let (x, y) = ((ndc.x + 1.0) * width * 0.5, (1.0 - ndc.y) * height * 0.5);
        let ray = sandbox.screen_ray(x, y);
        let hit = sandbox.panel_hit(ray).expect("visible world button");
        assert!(hit.front_facing && button.contains(hit.x, hit.y));
        let ready_pixel = sample(&rotating, x as u32, y as u32);
        assert!(
            ready_pixel[1] > ready_pixel[0],
            "world button is green before the click"
        );
        assert!(!sandbox.click(0.0, 0.0));
        click_hud(&mut sandbox, "cover");
        sandbox.draw(&view, 0.0);
        let covered = capture(&sandbox, &target);
        assert_ne!(
            sample(&covered, x as u32, y as u32),
            ready_pixel,
            "cube occludes the world button in the GPU pass"
        );
        assert!(cube_hit(ray, sandbox.cube_pose).unwrap() < hit.distance);
        assert!(sandbox.panel_hit(ray).is_none());
        assert!(!sandbox.click(x, y) && !sandbox.paused);

        click_hud(&mut sandbox, "cover");
        sandbox.draw(&view, BURST);
        assert!(sandbox.click(x, y));
        assert!(sandbox.paused);
        let angle = sandbox.angle;
        sandbox.draw(&view, 1.0);
        let paused = capture(&sandbox, &target);
        assert_eq!(sandbox.angle, angle);
        let paused_pixel = sample(&paused, x as u32, y as u32);
        assert!(
            paused_pixel[0] > paused_pixel[1],
            "world button changed color after the click"
        );
        assert!(sandbox.click(x, y));
        assert!(!sandbox.paused);

        verify_hud(&mut sandbox, &view, &target);
        println!(
            "{} verified atlas HUD, cooldown glow, additive particles, ray occlusion, gamepad cues, themes, and RTL",
            adapter.get_info().name
        );
    }

    fn hud_node(sandbox: &Sandbox, key: &str) -> NodeId {
        let layer = &sandbox.hud.layer;
        find_node(&layer.tree, layer.root, key).expect("sandbox HUD node")
    }

    fn hud_bounds(sandbox: &Sandbox, key: &str) -> Rect {
        sandbox
            .hud
            .layer
            .tree
            .bounds(hud_node(sandbox, key))
            .unwrap()
    }

    fn click_hud(sandbox: &mut Sandbox, key: &str) {
        let Rect {
            x,
            y,
            width,
            height,
        } = hud_bounds(sandbox, key);
        assert!(sandbox.click(x + width * 0.5, y + height * 0.5));
    }

    fn changed_in(before: &[[u8; 4]], after: &[[u8; 4]], stride: u32, rect: Rect) -> bool {
        (rect.y as u32..(rect.y + rect.height) as u32).any(|y| {
            (rect.x as u32..(rect.x + rect.width) as u32).any(|x| {
                let i = (y * stride + x) as usize;
                before[i] != after[i]
            })
        })
    }

    fn verify_hud(sandbox: &mut Sandbox, view: &wgpu::TextureView, target: &wgpu::Texture) {
        let gamepad = ActiveInputDevice::Gamepad;
        let pulse = hud_node(sandbox, "pulse");
        let theme = hud_node(sandbox, "theme");
        let card = hud_node(sandbox, "card");
        let locale = hud_node(sandbox, "locale");
        let title = hud_node(sandbox, "title");
        let status = hud_node(sandbox, "status");
        sandbox.hud.layer.tree.set_focus(None);
        assert!(sandbox.pad(Pad::Move(NavDirection::Right), gamepad));
        assert_eq!(sandbox.hud.layer.tree.focused(), Some(pulse));
        assert!(sandbox.pad(Pad::Move(NavDirection::Right), gamepad));
        assert_eq!(sandbox.hud.layer.tree.focused(), Some(theme));
        assert!(
            sandbox
                .hud
                .layer
                .tree
                .pseudo_state(theme)
                .contains(PseudoState::FOCUS_VISIBLE)
        );
        assert!(
            matches!(&sandbox.hud.last_cue, Some(cue) if cue.source == theme && cue.trigger == CueTrigger::Focus && cue.source_kind == ChangeSource::Gamepad)
        );
        assert!(sandbox.pad(Pad::Move(NavDirection::Left), gamepad));
        assert_eq!(sandbox.hud.layer.tree.focused(), Some(pulse));

        let ready = capture(sandbox, target);
        assert!(sandbox.pad(Pad::Confirm, gamepad));
        assert_eq!(sandbox.hud.cooldown, COOLDOWN);
        assert!(
            matches!(&sandbox.hud.last_cue, Some(cue) if cue.source == pulse && cue.trigger == CueTrigger::Click && cue.cue.0 == "sandbox/activate")
        );
        assert!(sandbox.take_rumble());
        assert!(!sandbox.take_rumble());
        assert!(sandbox.hud.layer.tree.pending_actions().is_empty());

        let [hud, _] = sandbox.draw(view, 0.24);
        assert_eq!(hud.custom_materials, 2);
        let count = sandbox.hud.layer.list.commands().iter().filter(|cmd| matches!(cmd,
            DrawCmd::CustomMaterial { material, vertex_count, .. }
                if *material == sandbox.hud.particle_material && *vertex_count == 6 * PARTICLES
        )).count();
        assert_eq!(count, 1, "all particles are pulled by one draw");
        let lit = capture(sandbox, target);
        sandbox.hud.burst_age = BURST;
        let [hud, _] = sandbox.draw(view, 0.0);
        assert_eq!(hud.custom_materials, 1);
        let unlit = capture(sandbox, target);
        assert!(
            lit.iter().zip(&unlit).any(|(a, b)| {
                a[1] > b[1].saturating_add(10) && a[0] >= b[0] && a[2] >= b[2] && a[3] == b[3]
            }),
            "additive particles brighten rendered pixels"
        );
        assert!(
            changed_in(
                &ready,
                &unlit,
                target.width(),
                hud_bounds(sandbox, "cooldown")
            ),
            "cooldown changes the shared glow shader output"
        );
        assert_eq!(
            sandbox.hud.layer.tree.kind(status),
            Some(&NodeKind::Text("Recharging".into()))
        );

        let tint = sandbox.hud.layer.tree.style(card).unwrap().tint;
        let remaining = sandbox.hud.cooldown;
        assert!(sandbox.pad(Pad::Move(NavDirection::Right), gamepad));
        assert!(sandbox.pad(Pad::Confirm, gamepad));
        assert_ne!(sandbox.hud.layer.tree.style(card).unwrap().tint, tint);
        assert_eq!(sandbox.hud.layer.tree.focused(), Some(theme));
        assert_eq!(sandbox.hud.cooldown, remaining);
        assert!(hud_bounds(sandbox, "pulse").x < hud_bounds(sandbox, "theme").x);

        click_hud(sandbox, "locale");
        let [rtl, _] = sandbox.draw(view, 0.0);
        let layer = &sandbox.hud.layer;
        assert_eq!(
            (layer.tree.root_locale(), layer.tree.root_direction()),
            (Some("he"), Direction::Rtl)
        );
        assert_eq!(
            layer.tree.kind(title),
            Some(&NodeKind::Text("מערכות טיסה".into()))
        );
        assert_eq!(layer.tree.focused(), Some(locale));
        assert!(hud_bounds(sandbox, "pulse").x > hud_bounds(sandbox, "theme").x);
        assert!(
            rtl.glyph_instances > 20
                && layer.list.glyphs().iter().any(|glyph| {
                    glyph.key.glyph_id != 0
                        && layer
                            .text
                            .font(glyph.key.font_id)
                            .is_some_and(|font| font.face.data.data() != ttf_noto_sans::REGULAR)
                })
        );

        assert!(sandbox.pad(Pad::Move(NavDirection::Up), gamepad));
        assert_eq!(sandbox.hud.layer.tree.focused(), Some(pulse));
        assert!(sandbox.pad(Pad::Move(NavDirection::Left), gamepad));
        assert_eq!(sandbox.hud.layer.tree.focused(), Some(theme));
        let [recharged, _] = sandbox.draw(view, COOLDOWN);
        assert_eq!(sandbox.hud.cooldown, 0.0);
        assert_eq!(recharged.custom_materials, 1);
        assert_eq!(
            sandbox.hud.layer.tree.kind(status),
            Some(&NodeKind::Text("הפעימה מוכנה".into()))
        );
    }

    fn read_assets() -> Result<Assets> {
        let dir = std::env::var_os("FRET_EXAMPLES_DIR").map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples"),
            PathBuf::from,
        );
        let read = |name: &str| {
            let path = dir.join(name);
            fs::read(&path).map_err(|error| format!("reading {} failed ({error})", path.display()))
        };
        Ok(Assets {
            hud: String::from_utf8(read(HUD_SOURCE)?)?,
            glow: String::from_utf8(read(GLOW_SHADER)?)?,
            particles: String::from_utf8(read(PARTICLE_SHADER)?)?,
            hebrew: read(HEBREW_FONT)?,
        })
    }

    pub fn run() -> Result<()> {
        let assets = read_assets()?;
        if std::env::args().any(|arg| arg == "--headless") {
            headless(assets);
        } else {
            EventLoop::new()?.run_app(&mut App {
                state: None,
                assets: Some(assets),
            })?;
        }
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use wasm_bindgen::prelude::{JsError, wasm_bindgen};
    use web_sys::HtmlCanvasElement;

    use super::{ActiveInputDevice, Assets, NavDirection, Pad, Sandbox};

    #[wasm_bindgen]
    pub struct BrowserSandbox {
        surface: wgpu::Surface<'static>,
        canvas: HtmlCanvasElement,
        config: wgpu::SurfaceConfiguration,
        sandbox: Sandbox,
    }

    impl std::fmt::Debug for BrowserSandbox {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("BrowserSandbox")
                .field("size", &self.sandbox.size)
                .finish_non_exhaustive()
        }
    }

    #[wasm_bindgen]
    impl BrowserSandbox {
        pub async fn create(
            canvas: HtmlCanvasElement,
            hud: String,
            glow: String,
            particles: String,
            hebrew: Vec<u8>,
        ) -> Result<BrowserSandbox, JsError> {
            let instance = wgpu::Instance::default();
            let surface = instance
                .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
                .map_err(js_error)?;
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    compatible_surface: Some(&surface),
                    ..Default::default()
                })
                .await
                .map_err(js_error)?;
            let mut limits =
                fret_wgpu::WgpuUiRenderer::required_limits().using_resolution(adapter.limits());
            // The particle material needs one caller storage binding in the vertex stage.
            limits.max_storage_buffers_per_shader_stage = 3;
            let (device, queue) = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    required_limits: limits,
                    required_features: fret_wgpu::WgpuUiRenderer::required_features(),
                    ..Default::default()
                })
                .await
                .map_err(js_error)?;
            let size = super::surface_extent(&device, [canvas.width(), canvas.height()]);
            let mut config = surface
                .get_default_config(&adapter, size[0], size[1])
                .ok_or_else(|| JsError::new("No compatible WebGPU canvas configuration"))?;
            let srgb = config.format.add_srgb_suffix();
            let format = if adapter.get_info().backend != wgpu::Backend::Gl
                && srgb != config.format
                && adapter
                    .get_texture_format_features(srgb)
                    .allowed_usages
                    .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
            {
                config.view_formats.push(srgb);
                srgb
            } else {
                config.format
            };
            surface.configure(&device, &config);
            let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let sandbox = Sandbox::new(
                &adapter,
                device,
                queue,
                format,
                size,
                1.0,
                Assets {
                    hud,
                    glow,
                    particles,
                    hebrew,
                },
            );
            if let Some(error) = validation.pop().await {
                return Err(js_error(error));
            }
            Ok(Self {
                surface,
                canvas,
                config,
                sandbox: sandbox.map_err(js_error)?,
            })
        }

        /// Clamps the requested physical backing size to the device limit and updates the CSS pixel scale.
        pub fn resize(&mut self, width: u32, height: u32, scale: f32) {
            if width == 0 || height == 0 || !scale.is_finite() || scale <= 0.0 {
                return;
            }
            let size @ [width, height] =
                super::surface_extent(&self.sandbox.device, [width, height]);
            if size != [self.config.width, self.config.height]
                || size != [self.canvas.width(), self.canvas.height()]
            {
                self.config.width = width;
                self.config.height = height;
                // Configuring a browser surface also resizes its canvas backing buffer.
                self.surface.configure(&self.sandbox.device, &self.config);
            }
            self.sandbox.resize(size, scale);
        }

        /// Presents one frame. Time is measured in seconds.
        pub fn frame(&mut self, dt: f32) -> Result<(), JsError> {
            use wgpu::CurrentSurfaceTexture::*;
            let dt = if dt.is_finite() {
                dt.clamp(0.0, 0.1)
            } else {
                0.0
            };
            match self.surface.get_current_texture() {
                Success(frame) | Suboptimal(frame) => self.sandbox.present(frame, dt),
                Outdated | Lost => self.surface.configure(&self.sandbox.device, &self.config),
                Validation => return Err(JsError::new("Invalid sandbox canvas surface")),
                _ => {}
            }
            Ok(())
        }

        /// Coordinates are relative to the canvas backing buffer, in physical pixels.
        pub fn click(&mut self, x: f32, y: f32) -> bool {
            self.sandbox.click(x, y)
        }

        /// Accepts up, down, left, right, or confirm from the keyboard or Gamepad API.
        pub fn input(&mut self, button: &str, gamepad: bool) -> bool {
            let input = match button {
                "up" => Pad::Move(NavDirection::Up),
                "down" => Pad::Move(NavDirection::Down),
                "left" => Pad::Move(NavDirection::Left),
                "right" => Pad::Move(NavDirection::Right),
                "confirm" => Pad::Confirm,
                _ => return false,
            };
            let device = if gamepad {
                ActiveInputDevice::Gamepad
            } else {
                ActiveInputDevice::Keyboard
            };
            self.sandbox.pad(input, device)
        }

        /// Consumes the haptic cue for the most recent gamepad activation.
        pub fn take_rumble(&mut self) -> bool {
            self.sandbox.take_rumble()
        }
    }

    fn js_error(error: impl std::fmt::Display) -> JsError {
        JsError::new(&error.to_string())
    }
}

fn main() {
    #[cfg(not(target_arch = "wasm32"))]
    native::run().expect("run sandbox");
}
