//! Extract → Prepare → Render backend for caller-owned wgpu passes.

mod admission;
mod backdrop;
mod clip;
mod geometry;
mod indexed_paint;
mod instances;
mod layers;
mod pipeline;
mod prepare;
mod primitive_shader;
mod quad_style;
mod record;
mod registry;
mod resources;
mod snap;
mod target;
mod texture_transaction;
mod uniforms;

use std::sync::{Arc, Mutex};

use fret_render::glyph::DEFAULT_GLYPH_DISPLAY_TRANSFER;
use fret_render::{
    BatchBreakCounts, BlendMode, ColorTransfer, DrawListCacheKey, MaterialId, PaintPayloadCacheKey,
    TextureId, UiSurface,
};
use rustc_hash::{FxHashMap, FxHashSet};
use thiserror::Error;

use crate::atlas::{ClippedInk, GlyphAtlas, GlyphAtlasBudget, GlyphInkCache, GlyphPins};
use crate::batch::{BatchKey, Batcher, Bounds, Pipeline};

use admission::SandboxPass;
pub use admission::{GpuAdmissionLimits, GpuAdmissionResource, SandboxRenderQuota};
pub use backdrop::BackdropSource;
use backdrop::{BackdropDraw, BackdropPipelines, BackdropState};
use clip::ClipState;
pub use fret_render::{QUAD_SHADER_PRELUDE, glyph::GammaParams};
use indexed_paint::PaintBuffers;
pub use layers::LayerPrepass;
pub(crate) use layers::bucket_extent;
use layers::{LayerGeometry, LayerState};
use pipeline::{BuiltinShaders, LayerBlendPipelines, PipelineSet};
pub use prepare::{InstanceUpload, StagingUploadToken};
use record::{PassPinPool, RenderSlotEntry};
pub use record::{RenderSlotCall, UiRenderPass};
pub(crate) use resources::texture_binding;
pub use resources::{ExternalTextureDesc, TextureLease, TextureSamplerDesc};
use resources::{FrameBuffers, TextureSlot, frame_layout, texture_layout};
pub use snap::ortho_projection;
use snap::{affine_xy, mul, transformed_bounds};
pub use target::{BackdropCapabilities, PassTargetKey, RendererCapabilities};
use texture_transaction::TextureChange;
pub use texture_transaction::TextureTransaction;
use uniforms::Uniforms;

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn noop_device() -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
    noop_device_with_limits(wgpu::Limits::default())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn noop_device_with_limits(limits: wgpu::Limits) -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::NOOP;
    desc.backend_options.noop = wgpu::NoopBackendOptions::enabled();
    let instance = wgpu::Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: limits,
        ..Default::default()
    }))
    .unwrap();
    (adapter, device, queue)
}

const IDENTITY: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];
type Matrix = [[f32; 4]; 4];

/// Pipeline and batching contract for one target of a named custom material.
#[derive(Debug)]
pub struct MaterialDesc<'a> {
    /// Attachment formats and raster state for which this pipeline was built.
    pub target: PassTargetKey,
    /// Caller-created pipeline using Fret's material layout for group 0.
    pub pipeline: wgpu::RenderPipeline,
    /// The fragment shader applies `fret_clip_coverage`. Required for shaped clips and world space.
    pub shader_clipped: bool,
    /// Four-vertex draws can share a batch. Other vertex counts always preserve paint order.
    pub batchable: bool,
    /// Caller layouts for groups 1, 2, and 3, in that order.
    pub extra_layouts: [Option<&'a wgpu::BindGroupLayout>; 3],
}

/// Errors emitted by [`WgpuUiRenderer`].
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RenderError {
    /// The renderer has no implementation for a command in the draw list.
    #[error("unsupported draw command")]
    UnsupportedDrawCommand,
    /// Clip, transform, or layer scopes are unbalanced or cross one another.
    #[error("draw list contains unbalanced or crossing clip, transform, or layer scopes")]
    UnbalancedDrawList,
    /// A draw references an unregistered texture ID.
    #[error("texture {0:?} is not registered")]
    MissingTexture(TextureId),
    /// An external texture's properties are incompatible with sampling by the renderer.
    #[error("external texture {id:?}: {reason}")]
    InvalidExternalTexture {
        /// ID being registered or replaced.
        id: TextureId,
        /// Which texture requirement failed.
        reason: &'static str,
    },
    /// wgpu rejected a view or bind group during external texture registration.
    #[error(
        "cannot bind external texture {id:?}. Supply a live, filterable 2D view from the renderer's device with TEXTURE_BINDING usage. {error}"
    )]
    ExternalTextureBinding {
        /// ID being registered or replaced.
        id: TextureId,
        /// wgpu error captured during registration.
        #[source]
        error: wgpu::Error,
    },
    /// The backend requires the asynchronous texture registration or staging API.
    #[error(
        "external texture validation is asynchronous on this backend. Use the async texture API"
    )]
    AsyncTextureValidation,
    /// A staging failure rolled back the texture transaction.
    #[error("texture transaction was rolled back after a staging error")]
    TextureTransactionAborted,
    /// A prepared pass references a staged texture that was rolled back or superseded.
    #[error(
        "a staged texture used by this pass was rolled back or superseded. Prepare the pass again"
    )]
    InvalidatedTextureCandidate,
    /// The material ID has no pipeline registered for the required target.
    #[error("custom material {0:?} is not registered for this pass target")]
    MissingMaterial(MaterialId),
    /// A required caller bind group is absent. Carries the material ID and group index.
    #[error("custom material {0:?} requires a bind group at group {1}")]
    MissingMaterialBindGroup(MaterialId, u32),
    /// A world-space draw uses a material without shader clipping.
    #[error("world-space material {0:?} must apply shader clipping")]
    WorldMaterialRequiresShaderClip(MaterialId),
    /// A shaped clip contains a draw whose material lacks shader clipping.
    #[error("material {0:?} must apply shader clipping inside a shaped clip")]
    ShapedMaterialRequiresShaderClip(MaterialId),
    /// A glyph run references an out-of-bounds glyph range.
    #[error("glyph run is outside the draw list glyph buffer")]
    InvalidGlyphRange,
    /// A quad references an absent decoration.
    #[error("quad decoration is outside the draw list decoration buffer")]
    InvalidDecoration,
    /// A command references a missing frame-local payload.
    #[error("draw command references data outside its draw list side table")]
    InvalidDrawPayload,
    /// The font resolver did not supply the requested local font ID.
    #[error("font {0} could not be resolved for glyph rasterization")]
    MissingFont(u32),
    /// The supplied face for a local font ID could not be loaded.
    #[error("font {0} contains invalid face data")]
    InvalidFont(u32),
    /// This frame's visible glyph working set cannot fit even after older GPU work drains.
    #[error("the visible glyph working set exceeds the atlas budget")]
    GlyphAtlasFull,
    /// The frame exceeds the device's storage binding limit for instance data.
    #[error("the frame's instance data exceeds the device storage binding limit")]
    InstanceBufferFull,
    /// The frame exceeds the device's storage binding limit for an indexed paint table.
    #[error("an indexed paint table exceeds the device storage binding limit")]
    PaintBufferFull,
    /// The frame exceeds a device limit for uniform storage or dynamic offsets.
    #[error("the frame uniforms exceed the device buffer or dynamic offset limit")]
    UniformBufferFull,
    /// The queue could not provide writable staging memory for the instance upload.
    #[error("the queue could not stage the instance upload")]
    InstanceUploadFailed,
    /// A caller-owned staging ring could not encode an upload.
    #[error(transparent)]
    Staging(#[from] crate::StagingError),
    /// The pass needs staged uniforms for a different view, or staged backdrop parameters.
    #[error("this recording needs a staging ring upload before it can draw")]
    RingUploadRequired,
    /// Recording requires acknowledgement of the prepared state's outstanding staging upload.
    #[error("the staging upload must be submitted before drawing this pass state")]
    StagingUploadNotSubmitted,
    /// The logical surface extent or scale is not finite and positive.
    #[error("surface size and scale must be finite and positive")]
    InvalidSurface,
    /// The physical attachment extent is zero or exceeds the device's 2D texture limit.
    #[error("attachment extent must be nonzero and within the device's 2D texture limit")]
    InvalidAttachmentExtent,
    /// Preparing the pass would exceed a configured GPU budget.
    #[error("GPU admission exceeded for {resource:?}: requested {requested}, limit {limit}")]
    GpuAdmissionExceeded {
        /// Resource or operation being limited.
        resource: GpuAdmissionResource,
        /// Amount of work or storage requested in the resource's units.
        requested: u64,
        /// Limit in the same units as `requested`.
        limit: u64,
    },
    /// Computing the attachment sample count overflowed.
    #[error("GPU attachment sample accounting overflowed")]
    GpuAdmissionOverflow,
    /// The color format lacks required blending support on this device.
    #[error("color format {0:?} does not support premultiplied blending on this device")]
    UnsupportedColorFormat(wgpu::TextureFormat),
    /// The requested sample count is unavailable for at least one attachment.
    #[error(
        "sample count {0} is unavailable for the pass attachments (Fret supports 1, 2, 4, and 8)"
    )]
    UnsupportedSampleCount(u32),
    /// The depth or stencil options are unsupported for the attachment format.
    #[error("unsupported depth/stencil format or options")]
    InvalidDepthStencil,
    /// The adapter or device lacks the renderer's required bindings or limits.
    #[error("adapter or device lacks the storage and dynamic uniform bindings required by Fret")]
    UnsupportedDevice,
    /// The device lacks bindings required by an indexed paint pipeline.
    #[error("the device lacks the additional bindings required for indexed paint")]
    UnsupportedIndexedPaint,
    /// The device has no suitable compositing target for isolated layers.
    #[error("no supported blendable and filterable color target for isolated layers")]
    UnsupportedLayerTarget,
    /// The pass state was created by another renderer.
    #[error("pass state belongs to a different renderer")]
    ForeignPassState,
    /// The target format or device cannot support backdrop capture and filtering.
    #[error(
        "screen backdrop blur requires a filterable scene color format and a supported blur target"
    )]
    UnsupportedBackdropTarget,
    /// The pass's depth or stencil state is incompatible with backdrop replay.
    #[error("a backdrop prefix cannot replay depth- or stencil-masked HUD draws")]
    UnsupportedBackdropDepthStencil,
    /// A material's backdrop pipeline differs from its main pass clipping or batching contract.
    #[error("backdrop material {0:?} must match the main pass clipping and batching modes")]
    IncompatibleBackdropMaterial(MaterialId),
    /// The supplied scene color texture is incompatible with the backdrop capture.
    #[error(
        "backdrop source must be a copyable single-sampled 2D texture matching the pass extent and format"
    )]
    InvalidBackdropSource,
    /// Backdrop blur was requested for a viewport other than the full attachment and depth range.
    #[error(
        "backdrop blur requires a full attachment viewport with depth range 0..1. Render each sub-viewport to a separate target, then composite it into the larger attachment"
    )]
    UnsupportedBackdropViewport,
    /// The prepared surface's physical extent differs from the backdrop attachment size.
    #[error(
        "the prepared surface's logical extent times its scale must match the backdrop attachment size. Prepare the surface for that physical extent or use a separate target"
    )]
    BackdropExtentMismatch,
    /// The backdrop pass used a projection other than the prepared screen projection.
    #[error("backdrop blur requires the prepared surface's screen projection. Use render_screen")]
    UnsupportedBackdropProjection,
    /// The backdrop scissor extends outside the attachment.
    #[error("backdrop scissor must fit within the attachment")]
    InvalidBackdropScissor,
    /// The recording scissor and backdrop prepass scissor differ.
    #[error(
        "backdrop scissor differs from the prepass. Supply the same scissor to prepare_layers_with_viewport and UiRenderPass::with_scissor"
    )]
    BackdropScissorMismatch,
    /// Layer or backdrop commands require a successful prepass before recording.
    #[error("record prepare_layers before rendering a frame with isolated layers or backdrop blur")]
    LayersNotPrepared,
    /// Recording a world-space surface requires an explicit projection.
    #[error("a world-space surface requires an explicit projection")]
    ProjectionRequired,
    /// A render slot was found inside an isolated layer instead of the caller's root pass.
    #[error("render slots are only supported in the root render pass")]
    RenderSlotInIsolatedLayer,
    /// The sandbox pass changed its prepared extent or required screen projection.
    #[error(
        "a sandbox pass requires its prepared attachment extent and, for screen UI, its normal projection"
    )]
    SandboxProjection,
    /// A sandbox pass requested a host render slot or custom GPU pipeline.
    #[error("sandbox passes cannot invoke host render slots or custom GPU pipelines")]
    SandboxHostDraw,
}

/// Statistics for a successfully prepared frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FrameStats {
    /// Quad instances prepared for built-in drawing pipelines.
    pub quad_instances: u32,
    /// Sprite instances prepared for atlas sampling.
    pub sprite_instances: u32,
    /// Text glyph and vector icon instances prepared for atlas sampling.
    pub glyph_instances: u32,
    /// Prepared draws sampling external texture views.
    pub external_textures: u32,
    /// Prepared instances using registered material pipelines.
    pub custom_materials: u32,
    /// Clip pushes and pops processed during preparation.
    pub clip_changes: u32,
    /// Draw calls represented by the prepared batches and their composites.
    pub draw_calls: u32,
    /// Counts grouped by the reason for each draw boundary.
    pub batch_breaks: BatchBreakCounts,
    /// Bytes uploaded to instance, clip, decoration, and indexed paint storage.
    pub instance_upload_bytes: u64,
    /// Public text and vector icon rasterizations, including attempts producing no ink.
    pub atlas_rasterizations: u32,
    /// Texels uploaded to the shared public atlas.
    pub atlas_upload_bytes: u64,
    /// Compositing render passes encoded by `prepare_layers`, excluding filter kernels.
    pub layer_pass_count: u32,
    /// Backdrop reduction and separable filtering passes encoded by `prepare_layers`.
    pub filter_pass_count: u32,
    /// Bytes copied by backdrop capture commands, counting each source region once.
    pub backdrop_copy_bytes: u64,
    /// Peak texture bytes owned by this pass state's layer and backdrop prepasses.
    pub peak_offscreen_attachment_bytes: u64,
    /// Public atlas page evictions or recycles. Does not include private text.
    pub glyph_evictions: u32,
    /// Public glyph raster requests deferred to the next preparation.
    pub deferred_glyph_rasters: u32,
}

impl FrameStats {
    /// Edits the fields of a statistics value and returns the updated value.
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }

    fn reset_prepasses(&mut self) {
        self.layer_pass_count = 0;
        self.filter_pass_count = 0;
        self.backdrop_copy_bytes = 0;
        self.peak_offscreen_attachment_bytes = 0;
    }

    fn backdrop_copy(&mut self, texture: &wgpu::Texture, [width, height]: [u32; 2]) {
        self.backdrop_copy_bytes += u64::from(width)
            * u64::from(height)
            * u64::from(texture.format().block_copy_size(None).unwrap_or(0));
    }
}

#[derive(Debug)]
struct Material {
    revision: u64,
    pipeline: wgpu::RenderPipeline,
    shader_clipped: bool,
    batchable: bool,
    extra_layouts: [Option<wgpu::BindGroupLayout>; 3],
    extra_groups: Mutex<[Option<wgpu::BindGroup>; 3]>,
}

#[derive(Debug)]
enum BatchResources {
    Quad,
    Sprite(TextureId),
    Glyph {
        binding: wgpu::BindGroup,
        distance: bool,
    },
    External(TextureId),
    Backdrop(usize),
    Layer(usize),
    Custom(Arc<Material>),
    RenderSlot(usize),
    Inactive,
}

#[derive(Debug)]
struct PreparedTexture {
    geometry_revision: u64,
    content_revision: u64,
    // Collection can consult a texture before clipping its last draw. Only recorded
    // batches pin a binding, including its candidate provenance.
    binding: Option<Arc<TextureSlot>>,
}

#[derive(Debug, Default)]
struct ResourceRevisions {
    textures: FxHashMap<TextureId, PreparedTexture>,
    materials: FxHashSet<(MaterialId, PassTargetKey, u64)>,
}

#[derive(Debug, Default)]
struct Geometry {
    clips: Vec<ClipState>,
    clip_records: Vec<clip::ClipRecord>,
    polygon_planes: Vec<clip::GpuClip>,
    transform_stack: Vec<(usize, fret_render::SnapMode)>,
    transforms: Vec<Matrix>,
    transform_ids: FxHashMap<[u32; 16], usize>,
    layers: LayerGeometry,
    backdrops: Vec<BackdropDraw>,
    render_slots: Vec<RenderSlotEntry>,
    batcher: Batcher,
    instances: instances::Instances,
    gpu_clips: Vec<clip::GpuClip>,
    sandbox_flux: Option<u64>,
    sandbox_scale: f32,
    sandbox_samples: u32,
    world_bounds: Option<Bounds>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PrepareSignature {
    draw_list: DrawListCacheKey,
    paint_payloads: Option<PaintPayloadCacheKey>,
    logical_size: (f32, f32),
    scale: f32,
    world_space: bool,
    admission: GpuAdmissionLimits,
    sandbox: Option<SandboxRenderQuota>,
    target: PassTargetKey,
}

#[derive(Debug)]
struct PreparedPass {
    queue: Option<wgpu::Queue>,
    signature: PrepareSignature,
    surface: UiSurface,
    awaiting_staging_submission: bool,
    whole_prepare_hit: bool,
    unresolved_font: bool,
    deferred_glyphs: bool,
    atlas_revision: u64,
    consulted_atlas: bool,
    viewport_size: [f32; 2],
    pixel_extent: [u32; 2],
    max_texture_dimension: u32,
}

impl PreparedPass {
    fn world_from_pixels(&self) -> Option<Matrix> {
        let UiSurface::WorldSpace3D {
            width,
            height,
            pixels_per_unit,
            model_matrix,
            ..
        } = self.surface
        else {
            return None;
        };
        let unit = pixels_per_unit.recip();
        let pixels_to_model = [
            [unit, 0.0, 0.0, 0.0],
            [0.0, -unit, 0.0, 0.0],
            [0.0, 0.0, unit, 0.0],
            [-width * unit * 0.5, height * unit * 0.5, 0.0, 1.0],
        ];
        Some(mul(model_matrix, pixels_to_model))
    }
}

/// Reusable instance storage, batching, and uniforms for one surface.
/// Submit all recorded draws before preparing this same state again.
#[derive(Debug)]
pub struct UiPassState {
    renderer_id: Arc<()>,
    frame_buffers: FrameBuffers,
    paint_buffers: Option<Box<PaintBuffers>>,
    uniforms: Mutex<Uniforms>,
    geometry: Geometry,
    resources: Vec<BatchResources>,
    revisions: ResourceRevisions,
    pipeline_pins: [Option<Arc<()>>; 2],
    glyph_pins: Arc<GlyphPins>,
    glyph_ink: GlyphInkCache,
    sandbox: Option<Box<SandboxPass>>,
    backdrop: Option<Box<BackdropState>>,
    layers: Option<Box<LayerState>>,
    prepared: Option<PreparedPass>,
    last_stats: FrameStats,
    hdr_white_scale: f32,
    hdr_headroom: Option<f32>,
    target_encoding: ColorTransfer,
    glyph_display_transfer: ColorTransfer,
}

impl Drop for UiPassState {
    fn drop(&mut self) {
        self.glyph_pins.retire();
    }
}

impl UiPassState {
    /// Drops transient compositing targets and the prepared frame's resource pins.
    /// Prepare again before recording. Commands already submitted retain their resources.
    pub fn purge_vram(&mut self) {
        self.prepared = None;
        self.paint_buffers = None;
        self.drop_compositing_targets();
        self.resources.clear();
        self.revisions.textures.clear();
        self.revisions.materials.clear();
        self.pipeline_pins = [None, None];
        self.glyph_pins.retire();
        self.glyph_pins = Arc::default();
        self.glyph_ink = GlyphInkCache::default();
        if let Some(sandbox) = &mut self.sandbox {
            sandbox.public.clear();
            if let Some(private) = &mut sandbox.private {
                private.clear();
            }
        }
        self.last_stats = FrameStats::default();
    }

    fn clear_glyph_pins(&mut self) {
        if let Some(pins) = Arc::get_mut(&mut self.glyph_pins) {
            pins.pages.clear();
        } else {
            self.glyph_pins.retire();
            self.glyph_pins = Arc::default();
        }
    }

    /// Number of backdrop captures required by the current screen pass.
    pub fn backdrop_count(&self) -> usize {
        self.prepared
            .as_ref()
            .and(self.backdrop.as_ref())
            .map_or(0, |backdrop| backdrop.count())
    }

    /// Number of visible isolated layer scopes in the current frame.
    pub fn layer_count(&self) -> usize {
        self.prepared
            .as_ref()
            .map_or(0, |_| self.geometry.layers.active_count)
    }

    /// Returns the latest preparation statistics, including any recorded prepass work.
    pub fn last_stats(&self) -> FrameStats {
        self.last_stats
    }

    /// Whether another prepare is needed to finish glyph work for the current frame.
    pub fn has_deferred_glyphs(&self) -> bool {
        self.prepared
            .as_ref()
            .is_some_and(|frame| frame.deferred_glyphs)
    }

    /// Sets the multiplier for linear RGB on `Rgba16Float`, `Rgba32Float`, and `Rgb10a2Unorm`.
    pub fn set_hdr_white_scale(&mut self, scale: f32) {
        if scale.is_finite() && scale > 0.0 {
            self.hdr_white_scale = scale;
        }
    }

    /// Applies the host's paper white and peak calibration to subsequent recording.
    /// This changes color uniforms without invalidating instances or glyphs.
    pub fn set_surface_calibration(&mut self, mapping: fret_render::SurfaceMapping) {
        self.hdr_white_scale = mapping.sdr_white_scale();
        self.hdr_headroom = Some(mapping.hdr_headroom());
    }

    /// Sets the output transfer for attachments without hardware sRGB encoding.
    /// Defaults to linear. With `Srgb`, the shader encodes before blending in sRGB space.
    pub fn set_target_encoding(&mut self, encoding: ColorTransfer) {
        self.target_encoding = encoding;
    }

    /// Sets the display transfer used to compensate the optical weight of grayscale text edges.
    /// Defaults to `Srgb` for linear blending presented through an sRGB display transfer.
    /// When the root blends in software sRGB, the root and its layers skip display compensation.
    /// HDR white scale is configured separately.
    /// Set this before recording the pass, including [`WgpuUiRenderer::prepare_layers`].
    pub fn set_glyph_display_transfer(&mut self, transfer: ColorTransfer) {
        self.glyph_display_transfer = transfer;
    }
}

pub(super) const MAX_GLYPH_PIN_SCRATCH_CAP: usize = 64;

/// Device-shared pipelines, glyph atlas, textures, and custom materials.
#[derive(Debug)]
pub struct WgpuUiRenderer {
    device: wgpu::Device,
    capabilities: RendererCapabilities,
    id: Arc<()>,
    frame_layout: wgpu::BindGroupLayout,
    textures_layout: wgpu::BindGroupLayout,
    sdf_layout: wgpu::BindGroupLayout,
    samplers: FxHashMap<TextureSamplerDesc, wgpu::Sampler>,
    shaders: BuiltinShaders,
    pipelines: FxHashMap<PassTargetKey, PipelineSet>,
    layer_pipelines: FxHashMap<(PassTargetKey, BlendMode, bool), LayerBlendPipelines>,
    backdrop_pipelines: Option<Box<BackdropPipelines>>,
    admission_limits: GpuAdmissionLimits,
    admission_geometry: Geometry,
    admission_revisions: ResourceRevisions,
    glyph_pin_scratch: Vec<crate::atlas::GlyphPagePin>,
    textures: FxHashMap<TextureId, Arc<TextureSlot>>,
    texture_changes: Vec<TextureChange>,
    material_names: FxHashMap<Box<str>, MaterialId>,
    materials: FxHashMap<(MaterialId, PassTargetKey), Arc<Material>>,
    atlas: GlyphAtlas,
    private_atlas: Option<Box<GlyphAtlas>>,
    gamma: GammaParams,
    registration_serial: u64,
    next_material_id: u32,
    pipeline_owners: FxHashMap<PassTargetKey, Arc<()>>,
    pass_pin_pool: Arc<PassPinPool>,
}

impl WgpuUiRenderer {
    /// Creates a renderer using the adapter that produced `device`.
    pub fn new(device: &wgpu::Device, adapter: &wgpu::Adapter) -> Result<Self, RenderError> {
        let capabilities = RendererCapabilities::for_device(adapter, device);
        let limits = device.limits();
        if !capabilities.storage_buffers
            || limits.max_bind_groups < 4
            || limits.max_dynamic_uniform_buffers_per_pipeline_layout < 1
            || limits.max_uniform_buffer_binding_size < uniforms::binding_size().get()
            || limits.max_storage_buffer_binding_size < size_of::<clip::GpuClip>() as u64
        {
            return Err(RenderError::UnsupportedDevice);
        }
        let frame_layout = frame_layout(device);
        let textures_layout = texture_layout(device);
        let sdf_layout =
            resources::sampled_texture_layout(device, wgpu::TextureViewDimension::D2Array);
        let linear = TextureSamplerDesc::LINEAR.create(device);
        let shaders = BuiltinShaders::new(device, &frame_layout, &textures_layout, &sdf_layout);
        let atlas = GlyphAtlas::new(&textures_layout, &sdf_layout, &linear);
        let mut samplers = FxHashMap::default();
        samplers.insert(TextureSamplerDesc::LINEAR, linear);
        Ok(Self {
            device: device.clone(),
            capabilities,
            id: Arc::new(()),
            frame_layout,
            textures_layout,
            sdf_layout,
            samplers,
            shaders,
            pipelines: FxHashMap::default(),
            layer_pipelines: FxHashMap::default(),
            backdrop_pipelines: None,
            admission_limits: GpuAdmissionLimits::default(),
            admission_geometry: Geometry::default(),
            admission_revisions: ResourceRevisions::default(),
            glyph_pin_scratch: Vec::new(),
            textures: FxHashMap::default(),
            texture_changes: Vec::new(),
            material_names: FxHashMap::default(),
            materials: FxHashMap::default(),
            atlas,
            private_atlas: None,
            gamma: GammaParams::platform_default(),
            registration_serial: 0,
            next_material_id: 1,
            pipeline_owners: FxHashMap::default(),
            pass_pin_pool: Arc::default(),
        })
    }

    /// Sets the limits used to admit subsequent preparations on this renderer.
    /// A rejected preparation leaves the last admitted pass available for recording.
    pub fn set_gpu_admission_limits(&mut self, limits: GpuAdmissionLimits) {
        self.admission_limits = limits;
    }

    /// Creates a reusable preparation state for one independently rendered surface.
    pub fn create_pass_state(&self) -> UiPassState {
        UiPassState {
            renderer_id: Arc::clone(&self.id),
            frame_buffers: FrameBuffers::new(&self.device),
            paint_buffers: None,
            uniforms: Mutex::default(),
            geometry: Geometry::default(),
            resources: Vec::new(),
            revisions: ResourceRevisions::default(),
            pipeline_pins: [None, None],
            glyph_pins: Arc::default(),
            glyph_ink: GlyphInkCache::default(),
            sandbox: None,
            backdrop: None,
            layers: None,
            prepared: None,
            last_stats: FrameStats::default(),
            hdr_white_scale: 1.0,
            hdr_headroom: None,
            target_encoding: ColorTransfer::Linear,
            glyph_display_transfer: DEFAULT_GLYPH_DISPLAY_TRANSFER,
        }
    }

    /// Creates independent budgets and texture residency for a restricted mount.
    /// Extract that mount into its own draw list and reuse the state for its presentation.
    pub fn create_sandbox_pass_state(&self, quota: SandboxRenderQuota) -> UiPassState {
        let mut state = self.create_pass_state();
        state.sandbox = Some(Box::new(SandboxPass::new(self, quota)));
        state
    }

    pub(crate) fn empty_glyph_atlas(&self) -> GlyphAtlas {
        GlyphAtlas::new(
            &self.textures_layout,
            &self.sdf_layout,
            &self.samplers[&TextureSamplerDesc::LINEAR],
        )
    }

    /// Tunes monochrome glyph coverage without reuploading glyphs or instances.
    /// Set this before recording, including [`Self::prepare_layers`].
    pub fn set_gamma(&mut self, gamma: GammaParams) {
        if gamma.is_valid() {
            self.gamma = gamma;
        }
    }

    /// Sets limits for the shared public glyph and vector mask atlas.
    /// Secret text has a separate budget of four pages and 4 MiB of texels.
    pub fn set_glyph_atlas_budget(&mut self, budget: GlyphAtlasBudget) {
        self.atlas.set_budget(budget);
    }

    /// Controls new public glyph and icon rasters per preparation. Cached tiles still draw.
    pub fn set_max_new_glyphs_per_frame(&mut self, maximum: std::num::NonZeroU32) {
        self.atlas.max_new_glyphs = maximum.get();
    }

    /// Fills the shared atlas for the supplied pens during loading, bypassing the raster quota.
    /// Use the draw list's font scope, target surface and active local transform.
    /// Returns the number of nonempty placements resident at the end of the call,
    /// including existing tiles. Temporarily deferred placements are not counted.
    pub fn prewarm_glyphs(
        &mut self,
        queue: &wgpu::Queue,
        scope: fret_render::FontScope,
        (surface, transform): (UiSurface, Matrix),
        glyphs: impl IntoIterator<Item = fret_render::PositionedGlyph>,
        fonts: &impl fret_render::FontResolver,
    ) -> Result<u32, RenderError> {
        let world = matches!(surface, UiSurface::WorldSpace3D { .. });
        let raster = snap::glyph_raster(surface.scale_factor(), transform, world);
        let distance = snap::glyph_distance(transform, world);
        let atlas = &mut self.atlas;
        atlas.collect_retired_pages();
        atlas.begin_frame();
        atlas.max_evictions = self.admission_limits.glyph_evictions(None);
        struct PrewarmGuard<'a> {
            atlas: &'a mut GlyphAtlas,
            saved_max: u32,
            scratch: &'a mut Vec<crate::atlas::GlyphPagePin>,
            pins: Vec<crate::atlas::GlyphPagePin>,
        }
        impl Drop for PrewarmGuard<'_> {
            fn drop(&mut self) {
                self.atlas.max_new_glyphs = self.saved_max;
                self.pins.clear();
                if self.pins.capacity() <= MAX_GLYPH_PIN_SCRATCH_CAP {
                    *self.scratch = std::mem::take(&mut self.pins);
                }
            }
        }
        let saved_max = std::mem::replace(&mut atlas.max_new_glyphs, u32::MAX);
        let pins = std::mem::take(&mut self.glyph_pin_scratch);
        let mut guard = PrewarmGuard {
            atlas,
            saved_max,
            scratch: &mut self.glyph_pin_scratch,
            pins,
        };
        let mut ink = ClippedInk::default();
        let mut placed = 0_u32;
        let result = glyphs.into_iter().try_for_each(|glyph| {
            guard
                .atlas
                .tile(
                    &self.device,
                    (scope, glyph, 0.0),
                    (raster, distance, fret_render::SnapMode::Pixel),
                    &|id| fonts.resolve_font(id),
                    (&mut guard.pins, &mut ink),
                    |_| true,
                )
                .map(|tile| placed = placed.saturating_add(u32::from(tile.is_some())))
        });
        guard.atlas.flush(queue)?;
        drop(guard);
        result.map(|()| placed)
    }

    /// Clears cached glyphs and invalidates prepare signatures.
    /// Previously prepared and recorded passes keep their pages.
    pub fn clear_glyph_atlas(&mut self) {
        self.atlas.clear();
        if let Some(atlas) = self.private_atlas.as_mut() {
            atlas.clear();
        }
    }

    /// Releases transient targets for these passes. On a memory warning, also evicts cached
    /// public and private glyphs. Passes from another renderer are ignored.
    pub fn purge_vram<'a>(
        &mut self,
        passes: impl IntoIterator<Item = &'a mut UiPassState>,
        memory_warning: bool,
    ) {
        for pass in passes {
            if Arc::ptr_eq(&pass.renderer_id, &self.id) {
                pass.purge_vram();
            }
        }
        if memory_warning {
            self.clear_glyph_atlas();
            self.reclaim_unused_glyph_pages();
        }
    }

    /// Releases atlas pages with no prepared or in-flight glyph tiles.
    /// Preparation also collects pages retired by a dropped pass, at the per-frame cap.
    pub fn reclaim_unused_glyph_pages(&mut self) -> usize {
        if let Some(atlas) = self.private_atlas.as_mut() {
            atlas.reclaim_unused_pages();
        }
        self.atlas.reclaim_unused_pages()
    }

    /// Counts resident pages in the shared public atlas.
    pub fn glyph_atlas_page_count(&self) -> usize {
        self.atlas.page_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ortho_projection_maps_screen_corners_to_ndc() {
        let m = ortho_projection(800.0, 600.0);
        assert_eq!(m[3][0], -1.0);
        assert_eq!(m[3][1], 1.0);
        assert!((m[0][0] * 800.0 + m[3][0] - 1.0).abs() < 1e-6);
        assert!((m[1][1] * 600.0 + m[3][1] + 1.0).abs() < 1e-6);
    }

    #[test]
    fn instance_layout_matches_wgsl_vec4_stride() {
        use super::{
            clip::GpuClip,
            instances::{GlyphInstance, MaterialInstance},
            uniforms::Globals,
        };
        assert_eq!(size_of::<GlyphInstance>(), 48);
        assert_eq!(size_of::<MaterialInstance>(), 96);
        assert_eq!(std::mem::offset_of!(MaterialInstance, payload), 16);
        assert_eq!(std::mem::offset_of!(MaterialInstance, clip), 80);
        assert_eq!(size_of::<GpuClip>(), 112);
        assert_eq!(size_of::<Globals>(), 192);
        assert_eq!(std::mem::offset_of!(Globals, attachment_size), 136);
        assert_eq!(std::mem::offset_of!(Globals, local_transform), 64);
        assert_eq!(std::mem::offset_of!(Globals, flags), 152);
        assert_eq!(std::mem::offset_of!(Globals, gamma_ratios), 160);
        assert_eq!(std::mem::offset_of!(Globals, glyph_contrast), 176);
    }
}
