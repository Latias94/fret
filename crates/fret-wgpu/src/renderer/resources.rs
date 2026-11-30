//! Device-shared bindings and pipelines, plus per-surface globals slots.

use std::{
    any::Any,
    mem::size_of,
    num::NonZeroU64,
    sync::{Arc, Mutex, PoisonError},
};

use bytemuck::{Pod, Zeroable};
use fret_render::{AlphaMode, BlendMode, ColorTransfer};

use super::{Matrix, PassTargetKey};

const CACHED_UNIFORMS_PER_TRANSFORM: usize = 4;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(super) struct Globals {
    pub view_proj: Matrix,
    pub viewport_size: [f32; 2],
    pub scale_factor: f32,
    pub target_encoding: u32,
    pub gamma: f32,
    pub contrast: f32,
    pub hdr_white_scale: f32,
    pub padding: f32,
    pub attachment_size: [f32; 2],
    pub attachment_padding: [f32; 2],
    pub local_transform: Matrix,
}

#[derive(Debug)]
struct UniformSlot {
    buffer: wgpu::Buffer,
    binding: wgpu::BindGroup,
    globals: Globals,
    in_flight: Arc<()>,
}

#[derive(Debug, Default)]
pub(super) struct Uniforms {
    by_transform: Vec<Vec<UniformSlot>>,
}

impl Uniforms {
    pub(super) fn truncate(&mut self, transforms: usize) {
        self.by_transform.truncate(transforms);
    }

    pub(super) fn bind(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        pass: &mut wgpu::RenderPass<'_>,
        transform: usize,
        globals: Globals,
    ) {
        if self.by_transform.len() <= transform {
            self.by_transform.resize_with(transform + 1, Vec::new);
        }
        let slots = &mut self.by_transform[transform];
        if let Some(slot) = slots.iter().find(|slot| slot.globals == globals) {
            slot.bind(pass);
            return;
        }
        // The renderer lock serializes acquisitions. Only command buffers own other references.
        if let Some(slot) = slots
            .iter_mut()
            .find(|slot| Arc::strong_count(&slot.in_flight) == 1)
        {
            queue.write_buffer(&slot.buffer, 0, bytemuck::bytes_of(&globals));
            slot.globals = globals;
            slot.bind(pass);
            return;
        }

        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fret surface globals"),
            size: size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&buffer, 0, bytemuck::bytes_of(&globals));
        let binding = buffer_binding(device, layout, &buffer);
        if slots.len() < CACHED_UNIFORMS_PER_TRANSFORM {
            let slot = UniformSlot {
                buffer,
                binding,
                globals,
                in_flight: Arc::new(()),
            };
            slot.bind(pass);
            slots.push(slot);
        } else {
            // The recorded pass owns this extra binding when all cached slots are in flight.
            pass.set_bind_group(0, &binding, &[]);
        }
    }
}

impl UniformSlot {
    fn bind(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_bind_group(0, &self.binding, &[]);
        // Also releases the slot if the caller discards the command buffer before submission.
        let in_flight = Arc::clone(&self.in_flight);
        pass.on_submitted_work_done(move || drop(in_flight));
    }
}

pub(super) fn buffer_layout(
    device: &wgpu::Device,
    ty: wgpu::BufferBindingType,
    size: usize,
) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Fret buffer layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: NonZeroU64::new(size as u64),
            },
            count: None,
        }],
    })
}

fn buffer_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Fret buffer binding"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    })
}

pub(super) fn instance_buffer(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    size: u64,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Fret UI instances"),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let binding = buffer_binding(device, layout, &buffer);
    (buffer, binding)
}

pub(super) fn texture_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Fret texture layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

pub(crate) fn texture_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Fret texture binding"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

pub(super) type PipelineSet = [wgpu::RenderPipeline; 4];

#[derive(Debug)]
pub(super) struct LayerBlendPipelines {
    pub(super) first: wgpu::RenderPipeline,
    pub(super) second: Option<wgpu::RenderPipeline>,
}

#[derive(Debug)]
pub(super) struct BuiltinShaders {
    shaders: [(wgpu::ShaderModule, wgpu::PipelineLayout); 4],
}

impl BuiltinShaders {
    const SOURCES: [(&str, &str); 4] = [
        ("Fret SDF quad", include_str!("../shaders/sdf_quad.wgsl")),
        ("Fret sprite", include_str!("../shaders/sprite.wgsl")),
        ("Fret glyph", include_str!("../shaders/glyph.wgsl")),
        (
            "Fret external texture",
            include_str!("../shaders/external_texture.wgsl"),
        ),
    ];

    pub(super) fn new(device: &wgpu::Device, layouts: [&wgpu::BindGroupLayout; 3]) -> Self {
        let layouts = layouts.map(Some);
        let shaders = std::array::from_fn(|index| {
            let (label, source) = Self::SOURCES[index];
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{source}").into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &layouts[..if index == 0 { 2 } else { 3 }],
                immediate_size: 0,
            });
            (module, layout)
        });
        Self { shaders }
    }

    pub(super) fn pipelines(&self, device: &wgpu::Device, target: PassTargetKey) -> PipelineSet {
        std::array::from_fn(|index| {
            let (module, layout) = &self.shaders[index];
            pipeline(
                device,
                layout,
                module,
                Self::SOURCES[index].0,
                target,
                wgpu::PrimitiveTopology::TriangleStrip,
                ("fs_main", wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            )
        })
    }

    pub(super) fn layer_blend(
        &self,
        device: &wgpu::Device,
        target: PassTargetKey,
        mode: BlendMode,
    ) -> LayerBlendPipelines {
        use wgpu::{BlendComponent, BlendFactor as F, BlendOperation, BlendState};
        let blend = |src_factor, dst_factor| BlendComponent {
            src_factor,
            dst_factor,
            operation: BlendOperation::Add,
        };
        let (module, layout) = &self.shaders[3];
        let create = |label, entry, color, alpha| {
            pipeline(
                device,
                layout,
                module,
                label,
                target,
                wgpu::PrimitiveTopology::TriangleStrip,
                (entry, BlendState { color, alpha }),
            )
        };
        let over_alpha = blend(F::One, F::OneMinusSrcAlpha);
        let (first, second) = match mode {
            BlendMode::SrcOver => unreachable!("SrcOver uses the external texture pipeline"),
            BlendMode::Screen => (
                create(
                    "Fret screen layer",
                    "fs_main",
                    blend(F::One, F::OneMinusSrc),
                    over_alpha,
                ),
                None,
            ),
            BlendMode::Additive => (
                create(
                    "Fret additive layer",
                    "fs_main",
                    blend(F::One, F::One),
                    over_alpha,
                ),
                None,
            ),
            // With premultiplied colors S and D, multiply is
            // D * (1 - Sa + S) + S * (1 - Da). Keep Da intact during the first draw.
            BlendMode::Multiply => (
                create(
                    "Fret multiply mask",
                    "fs_multiply_mask",
                    blend(F::Zero, F::OneMinusSrc),
                    blend(F::Zero, F::One),
                ),
                Some(create(
                    "Fret multiply source",
                    "fs_main",
                    blend(F::OneMinusDstAlpha, F::One),
                    over_alpha,
                )),
            ),
        };
        LayerBlendPipelines { first, second }
    }
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    label: &str,
    target: PassTargetKey,
    topology: wgpu::PrimitiveTopology,
    (fragment_entry, blend): (&str, wgpu::BlendState),
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology,
            ..Default::default()
        },
        depth_stencil: target.depth_format.map(|format| wgpu::DepthStencilState {
            format,
            depth_write_enabled: Some(false),
            depth_compare: target.effective_depth_compare(),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: target.sample_count,
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fragment_entry),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target.color_format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Addressing and filtering for a registered 2D texture view.
/// Defaults to clamp-to-edge and nearest filtering. `ClampToBorder` requires the
/// corresponding optional wgpu device feature.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct TextureSamplerDesc {
    pub address_mode_u: wgpu::AddressMode,
    pub address_mode_v: wgpu::AddressMode,
    pub mag_filter: wgpu::FilterMode,
    pub min_filter: wgpu::FilterMode,
    pub mipmap_filter: wgpu::MipmapFilterMode,
}

impl TextureSamplerDesc {
    /// Clamp-to-edge with bilinear sampling and nearest mip selection.
    pub const LINEAR: Self = Self {
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
    };

    pub(super) fn create(self, device: &wgpu::Device) -> wgpu::Sampler {
        device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Fret texture sampler"),
            address_mode_u: self.address_mode_u,
            address_mode_v: self.address_mode_v,
            mag_filter: self.mag_filter,
            min_filter: self.min_filter,
            mipmap_filter: self.mipmap_filter,
            ..Default::default()
        })
    }
}

/// A filterable 2D view used by an external-texture or sprite draw.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ExternalTextureDesc {
    pub view: wgpu::TextureView,
    pub transfer: ColorTransfer,
    pub alpha: AlphaMode,
    pub sampler: TextureSamplerDesc,
    /// Optional lease on the caller's backing resource, for example a pooled render target.
    pub owner: Option<TextureLease>,
}

/// A caller-owned resource retained until its recorded passes finish.
#[cfg(not(target_arch = "wasm32"))]
pub type TextureLease = Arc<dyn Any + Send + Sync>;
/// A caller-owned resource retained on the WebGPU thread until its recorded passes finish.
#[cfg(target_arch = "wasm32")]
pub type TextureLease = Arc<dyn Any>;

impl ExternalTextureDesc {
    pub fn new(
        view: wgpu::TextureView,
        transfer: ColorTransfer,
        alpha: AlphaMode,
        sampler: TextureSamplerDesc,
    ) -> Self {
        Self {
            view,
            transfer,
            alpha,
            sampler,
            owner: None,
        }
    }

    pub fn with_owner(mut self, owner: TextureLease) -> Self {
        self.owner = Some(owner);
        self
    }

    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }

    /// Samples the default view of an owned texture and retains its backing resource.
    pub fn from_texture(
        texture: wgpu::Texture,
        transfer: ColorTransfer,
        alpha: AlphaMode,
        sampler: TextureSamplerDesc,
    ) -> Self {
        Self::new(
            texture.create_view(&Default::default()),
            transfer,
            alpha,
            sampler,
        )
        .with_owner(Arc::new(texture))
    }

    pub(super) fn sample_flags(&self) -> u32 {
        u32::from(self.alpha == AlphaMode::Premultiplied)
            | (u32::from(self.transfer == ColorTransfer::Srgb) << 1)
    }
}

#[derive(Debug, Clone)]
pub(super) struct TextureBinding {
    pub group: wgpu::BindGroup,
    pub owner: Option<TextureLease>,
}

#[derive(Debug)]
pub(super) struct TextureSlot {
    pub revision: u64,
    pub flags: u32,
    binding: Arc<Mutex<Option<TextureBinding>>>,
    #[cfg(feature = "vello")]
    staged: Option<Mutex<Option<TextureBinding>>>,
}

impl TextureSlot {
    pub(super) fn new(revision: u64, flags: u32, binding: TextureBinding) -> Self {
        Self {
            revision,
            flags,
            binding: Arc::new(Mutex::new(Some(binding))),
            #[cfg(feature = "vello")]
            staged: None,
        }
    }

    pub(super) fn replace_binding(&self, binding: TextureBinding) {
        #[cfg(feature = "vello")]
        if let Some(staged) = &self.staged {
            let mut pending = staged.lock().unwrap_or_else(PoisonError::into_inner);
            if pending.is_some() {
                let old = pending.replace(binding);
                drop(pending);
                drop(old);
                return;
            }
        }
        let old = self
            .binding
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(binding);
        drop(old);
    }

    #[cfg(feature = "vello")]
    pub(super) fn staged(
        revision: u64,
        flags: u32,
        binding: TextureBinding,
        original: Option<&Self>,
    ) -> Self {
        Self {
            revision,
            flags,
            binding: original.filter(|slot| slot.flags == flags).map_or_else(
                || Arc::new(Mutex::new(None)),
                |slot| Arc::clone(&slot.binding),
            ),
            staged: Some(Mutex::new(Some(binding))),
        }
    }

    #[cfg(feature = "vello")]
    pub(super) fn finish_staging(&self, publish: bool) {
        if let Some(staged) = &self.staged {
            let candidate = staged.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(binding) = candidate.filter(|_| publish) {
                self.replace_binding(binding);
            }
        }
    }

    fn current_binding(&self) -> Option<TextureBinding> {
        #[cfg(feature = "vello")]
        if let Some(staged) = &self.staged
            && let Some(binding) = staged
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        {
            return Some(binding);
        }
        self.binding
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn bind(&self, pass: &mut wgpu::RenderPass<'_>) -> bool {
        let Some(binding) = self.current_binding() else {
            return false;
        };
        pass.set_bind_group(2, &binding.group, &[]);
        if let Some(owner) = binding.owner {
            #[cfg(target_arch = "wasm32")]
            let owner = web_lease::PendingLease::new(owner);
            pass.on_submitted_work_done(move || drop(owner));
        }
        true
    }
}

#[cfg(target_arch = "wasm32")]
mod web_lease {
    use std::{
        cell::RefCell,
        sync::atomic::{AtomicU64, Ordering},
    };

    use rustc_hash::FxHashMap;

    use super::TextureLease;

    thread_local! {
        static LEASES: RefCell<FxHashMap<u64, TextureLease>> = RefCell::default();
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);

    // wgpu takes a Send completion closure even though WebGPU runs it on the owning thread.
    // Capturing this ID also releases an unsubmitted lease when its command buffer is dropped.
    pub(super) struct PendingLease(u64);

    impl PendingLease {
        pub(super) fn new(owner: TextureLease) -> Self {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            LEASES.with(|leases| leases.borrow_mut().insert(id, owner));
            Self(id)
        }
    }

    impl Drop for PendingLease {
        fn drop(&mut self) {
            // A user-owned lease may itself drop a submission. Release the borrow first.
            let _ = LEASES.try_with(|leases| leases.borrow_mut().remove(&self.0));
        }
    }
}

/// Bindings and procedural quad helpers for custom WGSL materials.
/// `params[0..4]` holds the payload bytes, `params[4].x` its length in bytes,
/// and `params[4].y` the effective opacity. Call `clip_coverage(input, item)` before divergent
/// fragment control flow and multiply the premultiplied output by the resulting coverage.
/// Pass linear premultiplied output to `target_color` for HDR white scaling and target encoding.
pub const QUAD_SHADER_PRELUDE: &str = r"
struct Globals {
    view_proj: mat4x4<f32>,
    viewport_size: vec2<f32>,
    scale_factor: f32,
    // 0 is linear, 1 is hardware sRGB, and 2 is software sRGB.
    target_encoding: u32,
    gamma: f32,
    contrast: f32,
    hdr_white_scale: f32,
    padding: f32,
    attachment_size: vec2<f32>,
    local_transform: mat4x4<f32>,
}
struct QuadInstance {
    bounds: vec4<f32>,
    clip_rect: vec4<f32>,
    params: array<vec4<f32>, 5>,
    auxiliary: vec4<u32>,
}
struct QuadVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(1) unit: vec2<f32>,
    @location(2) surface_position: vec4<f32>,
    @location(3) @interpolate(flat) instance: u32,
}
@group(0) @binding(0) var<uniform> globals: Globals;
@group(1) @binding(0) var<storage, read> instances: array<QuadInstance>;

fn quad_vertex(vertex: u32, instance: u32, padding: f32) -> QuadVertex {
    let bounds = instances[instance].bounds;
    let unit = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
    let point = bounds.xy - padding + unit * (bounds.zw + 2.0 * padding);
    let surface = globals.local_transform * vec4<f32>(point, 0.0, 1.0);
    return QuadVertex(globals.view_proj * surface, point, unit, surface, instance);
}

fn outside_clip(in_vertex: QuadVertex, rect: vec4<f32>) -> bool {
    let surface = in_vertex.surface_position;
    if surface.w == 0.0 { return true; }
    let point = surface.xy / surface.w;
    return any(point < rect.xy) || any(point >= rect.zw);
}

fn clip_local(shape: QuadInstance, position: vec4<f32>) -> vec3<f32> {
    return vec3<f32>(dot(shape.params[0], position), dot(shape.params[1], position),
                     dot(shape.params[2], position));
}

fn clip_distance(shape: QuadInstance, local: vec3<f32>) -> f32 {
    // Scaling the SDF by w preserves its zero contour without dividing at the horizon.
    let w = max(local.z, 0.0);
    let half_size = (shape.bounds.zw * 0.5) * w;
    let p = local.xy - shape.bounds.xy * w - half_size;
    let r = shape.params[3];
    let corner = select(select(r.x, r.y, p.x >= 0.0), select(r.w, r.z, p.x >= 0.0), p.y >= 0.0);
    let radius = min(corner * w, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + radius;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

fn clip_coverage(input: QuadVertex, item: QuadInstance) -> f32 {
    let position = input.surface_position;
    // Sample derivatives uniformly. The storage-driven clip chain can diverge across quads.
    let dx = dpdx(position);
    let dy = dpdy(position);
    if outside_clip(input, item.clip_rect) { return 0.0; }
    var coverage = 1.0;
    var index = item.auxiliary.x;
    while index != 0u {
        let shape = instances[index];
        let local = clip_local(shape, position);
        if local.z <= 0.0 { return 0.0; }
        let distance = clip_distance(shape, local);
        let gradient = vec2<f32>(clip_distance(shape, local + clip_local(shape, dx)),
                                 clip_distance(shape, local + clip_local(shape, dy))) - distance;
        let aa = max(length(gradient), 0.00001);
        coverage = min(coverage, clamp(0.5 - distance / aa, 0.0, 1.0));
        if coverage == 0.0 { return 0.0; }
        index = shape.auxiliary.x;
    }
    return coverage;
}

fn premultiply(color: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(color.rgb * color.a, color.a);
}

fn target_color(color: vec4<f32>) -> vec4<f32> {
    let rgb = color.rgb * globals.hdr_white_scale;
    if globals.target_encoding == 2u {
        if color.a <= 0.0 { return vec4<f32>(0.0); }
        let straight = clamp(rgb / color.a, vec3<f32>(0.0), vec3<f32>(1.0));
        let cutoff = vec3<f32>(0.0031308);
        let srgb = select(1.055 * pow(max(straight, cutoff), vec3<f32>(1.0 / 2.4)) - 0.055,
                          12.92 * straight, straight <= cutoff);
        return vec4<f32>(srgb * color.a, color.a);
    }
    return vec4<f32>(rgb, color.a);
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    let base = max((rgb + 0.055) / 1.055, vec3<f32>(0.04045 / 12.92));
    return select(pow(base, vec3<f32>(2.4)), rgb / 12.92, rgb <= vec3<f32>(0.04045));
}

fn sampled_color(texel: vec4<f32>, tint: vec4<f32>, flags: u32) -> vec4<f32> {
    let associated = (flags & 1u) != 0u;
    var rgb = texel.rgb;
    if (flags & 2u) != 0u {
        if associated {
            if texel.a > 0.0 {
                rgb = srgb_to_linear(min(rgb / texel.a, vec3<f32>(1.0))) * texel.a;
            } else {
                rgb = vec3<f32>(0.0);
            }
        } else {
            rgb = srgb_to_linear(rgb);
        }
    }
    let weight = tint.a * select(texel.a, 1.0, associated);
    return target_color(vec4<f32>(rgb * tint.rgb * weight, texel.a * tint.a));
}
";
