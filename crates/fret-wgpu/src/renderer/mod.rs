//! Extract → Prepare → Render backend for caller-owned wgpu passes.

mod admission;
mod backdrop;
mod clip;
mod geometry;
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
#[cfg(feature = "vello")]
mod texture_transaction;
mod uniforms;

use std::sync::{Arc, Mutex};

use fret_render::{
    BatchBreakCounts, BlendMode, ColorTransfer, DrawListCacheKey, MaterialId, TextureId, UiSurface,
};
use rustc_hash::{FxHashMap, FxHashSet};
use thiserror::Error;

use crate::atlas::{GlyphAtlas, GlyphAtlasBudget, GlyphPins};
use crate::batch::{BatchKey, Batcher, Bounds, Pipeline};

pub use admission::{GpuAdmissionLimits, GpuAdmissionResource};
pub use backdrop::BackdropSource;
use backdrop::{BackdropDraw, BackdropPipelines, BackdropState};
use clip::ClipState;
pub use fret_render::QUAD_SHADER_PRELUDE;
pub(crate) use layers::bucket_extent;
use layers::{LayerGeometry, LayerState};
use pipeline::{BuiltinShaders, LayerBlendPipelines, PipelineSet};
pub use prepare::{InstanceUpload, StagingUploadToken};
use record::RenderSlotEntry;
pub use record::{RenderSlotCall, UiRenderPass};
pub(crate) use resources::texture_binding;
pub use resources::{ExternalTextureDesc, TextureLease, TextureSamplerDesc};
use resources::{FrameBuffers, TextureSlot, frame_layout, texture_layout};
pub use snap::ortho_projection;
use snap::{affine_xy, mul, transformed_bounds};
pub use target::{PassTargetKey, RendererCapabilities};
#[cfg(feature = "vello")]
pub use texture_transaction::TextureTransaction;
use uniforms::Uniforms;

#[cfg(all(test, not(target_arch = "wasm32")))]
fn noop_device() -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::NOOP;
    desc.backend_options.noop = wgpu::NoopBackendOptions::enabled();
    let instance = wgpu::Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    (adapter, device, queue)
}

const IDENTITY: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];
type Matrix = [[f32; 4]; 4];

/// Monochrome glyph coverage adjustment. Defaults preserve the rasterized mask.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GammaParams {
    pub gamma: f32,
    pub contrast: f32,
    pub gamma_ratios: [f32; 4],
}

impl Default for GammaParams {
    fn default() -> Self {
        Self {
            gamma: 1.0,
            contrast: 0.0,
            gamma_ratios: [0.0; 4],
        }
    }
}

impl GammaParams {
    /// Builds grayscale glyph tuning using GPUI's DirectWrite-derived gamma fit.
    ///
    /// Selects coefficients at the nearest tenth in `1.0..=2.2` and floors contrast at zero.
    /// Non-finite inputs use the neutral gamma or contrast, respectively.
    pub fn from_gamma_and_contrast(gamma: f32, contrast: f32) -> Self {
        const RATIOS: [[f32; 4]; 13] = [
            [0.0000, 0.0000, 0.0000, 0.0000],
            [0.0166, -0.0807, 0.2227, -0.0751],
            [0.0350, -0.1760, 0.4325, -0.1370],
            [0.0543, -0.2821, 0.6302, -0.1876],
            [0.0739, -0.3963, 0.8167, -0.2287],
            [0.0933, -0.5161, 0.9926, -0.2616],
            [0.1121, -0.6395, 1.1588, -0.2877],
            [0.1300, -0.7649, 1.3159, -0.3080],
            [0.1469, -0.8911, 1.4644, -0.3234],
            [0.1627, -1.0170, 1.6051, -0.3347],
            [0.1773, -1.1420, 1.7385, -0.3426],
            [0.1908, -1.2652, 1.8650, -0.3476],
            [0.2031, -1.3864, 1.9851, -0.3501],
        ];
        const NORM_13: f32 = 65_536.0 / (255.0 * 255.0);
        const NORM_24: f32 = 256.0 / 255.0;
        let gamma = if gamma.is_finite() {
            gamma.clamp(1.0, 2.2)
        } else {
            1.0
        };
        let contrast = if contrast.is_finite() {
            contrast.max(0.0)
        } else {
            0.0
        };
        let index = (gamma * 10.0).round() as usize - 10;
        let [bias_slope, bias, gain_slope, gain] = RATIOS[index];
        Self {
            gamma,
            contrast,
            gamma_ratios: [
                bias_slope * NORM_13,
                bias * NORM_24,
                gain_slope * NORM_13,
                gain * NORM_24,
            ],
        }
    }

    /// Calibrated coverage for native desktop text. Headless renderers default to neutral.
    pub fn platform_default() -> Self {
        if cfg!(target_os = "windows") {
            Self::from_gamma_and_contrast(1.8, 0.5)
        } else if cfg!(any(target_os = "macos", target_os = "linux")) {
            Self::from_gamma_and_contrast(1.8, 1.0)
        } else {
            Self::default()
        }
    }
}

/// Pipeline and batching contract for one target of a named custom material.
#[derive(Debug)]
pub struct MaterialDesc<'a> {
    pub target: PassTargetKey,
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
    #[error("unsupported draw command")]
    UnsupportedDrawCommand,
    #[error("draw list contains unbalanced or crossing clip, transform, or layer scopes")]
    UnbalancedDrawList,
    #[error("texture {0:?} is not registered")]
    MissingTexture(TextureId),
    #[error("external texture {id:?}: {reason}")]
    InvalidExternalTexture { id: TextureId, reason: &'static str },
    #[error(
        "cannot bind external texture {id:?}. Supply a live, filterable 2D view from the renderer's device with TEXTURE_BINDING usage. {error}"
    )]
    ExternalTextureBinding {
        id: TextureId,
        #[source]
        error: wgpu::Error,
    },
    #[error(
        "external texture validation is asynchronous on this backend. Use the async texture API"
    )]
    AsyncTextureValidation,
    #[cfg(feature = "vello")]
    #[error("texture transaction was rolled back after a staging error. Drop its encoder")]
    TextureTransactionAborted,
    #[error("custom material {0:?} is not registered for this pass target")]
    MissingMaterial(MaterialId),
    #[error("custom material {0:?} requires a bind group at group {1}")]
    MissingMaterialBindGroup(MaterialId, u32),
    #[error("world-space material {0:?} must apply shader clipping")]
    WorldMaterialRequiresShaderClip(MaterialId),
    #[error("material {0:?} must apply shader clipping inside a shaped clip")]
    ShapedMaterialRequiresShaderClip(MaterialId),
    #[error("glyph run is outside the draw list glyph buffer")]
    InvalidGlyphRange,
    #[error("quad decoration is outside the draw list decoration buffer")]
    InvalidDecoration,
    #[error("draw command references data outside its draw list side table")]
    InvalidDrawPayload,
    #[error("font {0} could not be resolved for glyph rasterization")]
    MissingFont(u32),
    #[error("font {0} contains invalid face data")]
    InvalidFont(u32),
    #[error("glyph atlas budget cannot accommodate the tile while live pages are pinned")]
    GlyphAtlasFull,
    #[error("the frame's instance data exceeds the device storage binding limit")]
    InstanceBufferFull,
    #[error("the frame uniforms exceed the device buffer or dynamic offset limit")]
    UniformBufferFull,
    #[error("the queue could not stage the instance upload")]
    InstanceUploadFailed,
    #[error("the staging upload must be submitted before drawing this pass state")]
    StagingUploadNotSubmitted,
    #[error("surface size and scale must be finite and positive")]
    InvalidSurface,
    #[error("attachment extent must be nonzero and within the device's 2D texture limit")]
    InvalidAttachmentExtent,
    #[error("GPU admission exceeded for {resource:?}: requested {requested}, limit {limit}")]
    GpuAdmissionExceeded {
        resource: GpuAdmissionResource,
        requested: u64,
        limit: u64,
    },
    #[error("GPU attachment sample accounting overflowed")]
    GpuAdmissionOverflow,
    #[error("color format {0:?} does not support premultiplied blending on this device")]
    UnsupportedColorFormat(wgpu::TextureFormat),
    #[error(
        "sample count {0} is unavailable for the pass attachments (Fret supports 1, 2, 4, and 8)"
    )]
    UnsupportedSampleCount(u32),
    #[error("unsupported depth/stencil format or options")]
    InvalidDepthStencil,
    #[error("adapter or device lacks the storage and dynamic uniform bindings required by Fret")]
    UnsupportedDevice,
    #[error("no supported blendable and filterable color target for isolated layers")]
    UnsupportedLayerTarget,
    #[error("pass state belongs to a different renderer")]
    ForeignPassState,
    #[error(
        "screen backdrop blur requires a filterable scene color format and a supported blur target"
    )]
    UnsupportedBackdropTarget,
    #[error("a backdrop prefix cannot replay depth- or stencil-masked HUD draws")]
    UnsupportedBackdropDepthStencil,
    #[error("backdrop material {0:?} must match the main pass clipping and batching modes")]
    IncompatibleBackdropMaterial(MaterialId),
    #[error(
        "backdrop source must be a copyable single-sampled 2D texture matching the pass extent and format"
    )]
    InvalidBackdropSource,
    #[error(
        "backdrop blur requires a full attachment viewport with depth range 0..1. Render each sub-viewport to a separate target, then composite it into the larger attachment"
    )]
    UnsupportedBackdropViewport,
    #[error(
        "the prepared surface's logical extent times its scale must match the backdrop attachment size. Prepare the surface for that physical extent or use a separate target"
    )]
    BackdropExtentMismatch,
    #[error("backdrop blur requires the prepared surface's screen projection. Use render_screen")]
    UnsupportedBackdropProjection,
    #[error("backdrop scissor must fit within the attachment")]
    InvalidBackdropScissor,
    #[error(
        "backdrop scissor differs from the prepass. Supply the same scissor to prepare_layers_with_viewport and UiRenderPass::with_scissor"
    )]
    BackdropScissorMismatch,
    #[error("record prepare_layers before rendering a frame with isolated layers or backdrop blur")]
    LayersNotPrepared,
    #[error("a world-space surface requires an explicit projection")]
    ProjectionRequired,
    #[error("render slots are only supported in the root render pass")]
    RenderSlotInIsolatedLayer,
}

/// Statistics for a successfully prepared frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FrameStats {
    pub quad_instances: u32,
    pub sprite_instances: u32,
    pub glyph_instances: u32,
    pub external_textures: u32,
    pub custom_materials: u32,
    pub clip_changes: u32,
    pub draw_calls: u32,
    /// Counts grouped by the reason for each draw boundary.
    pub batch_breaks: BatchBreakCounts,
    /// Bytes uploaded to instance storage, including shared clip and decoration records.
    pub instance_upload_bytes: u64,
    /// Text glyph and vector icon rasterizations, including attempts producing no ink.
    pub atlas_rasterizations: u32,
    pub atlas_upload_bytes: u64,
}

impl FrameStats {
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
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
    Sprite(Arc<TextureSlot>),
    Glyph(wgpu::BindGroup),
    External(Arc<TextureSlot>),
    Backdrop(usize),
    Layer(usize),
    Custom(Arc<Material>),
    RenderSlot(usize),
    Inactive,
}

#[derive(Debug, Default)]
struct ResourceRevisions {
    textures: FxHashSet<(TextureId, u64)>,
    materials: FxHashSet<(MaterialId, PassTargetKey, u64)>,
}

#[derive(Debug, Default)]
struct Geometry {
    clips: Vec<ClipState>,
    clip_records: Vec<clip::ClipRecord>,
    polygon_planes: Vec<clip::GpuClip>,
    transform_stack: Vec<usize>,
    transforms: Vec<Matrix>,
    transform_ids: FxHashMap<[u32; 16], usize>,
    layers: LayerGeometry,
    backdrops: Vec<BackdropDraw>,
    render_slots: Vec<RenderSlotEntry>,
    batcher: Batcher,
    instances: instances::Instances,
    gpu_clips: Vec<clip::GpuClip>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PrepareSignature {
    draw_list: DrawListCacheKey,
    logical_size: (f32, f32),
    scale: f32,
    world_space: bool,
    snap_screen: bool,
    admission: GpuAdmissionLimits,
    target: PassTargetKey,
}

#[derive(Debug)]
struct PreparedPass {
    queue: wgpu::Queue,
    signature: PrepareSignature,
    surface: UiSurface,
    awaiting_staging_submission: bool,
    unresolved_font: bool,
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
    uniforms: Mutex<Uniforms>,
    geometry: Geometry,
    resources: Vec<BatchResources>,
    revisions: ResourceRevisions,
    pipeline_pins: [Option<Arc<()>>; 2],
    glyph_pins: Arc<GlyphPins>,
    backdrop: Option<Box<BackdropState>>,
    layers: Option<Box<LayerState>>,
    prepared: Option<PreparedPass>,
    last_stats: FrameStats,
    hdr_white_scale: f32,
    target_encoding: ColorTransfer,
    glyph_display_transfer: ColorTransfer,
}

impl Drop for UiPassState {
    fn drop(&mut self) {
        self.glyph_pins.retire();
    }
}

impl UiPassState {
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

    pub fn last_stats(&self) -> FrameStats {
        self.last_stats
    }

    /// Sets the multiplier for linear RGB on `Rgba16Float`, `Rgba32Float`, and `Rgb10a2Unorm`.
    pub fn set_hdr_white_scale(&mut self, scale: f32) {
        if scale.is_finite() && scale > 0.0 {
            self.hdr_white_scale = scale;
        }
    }

    /// Sets the output transfer for attachments without hardware sRGB encoding.
    /// Defaults to linear. With `Srgb`, the shader encodes before blending in sRGB space.
    pub fn set_target_encoding(&mut self, encoding: ColorTransfer) {
        self.target_encoding = encoding;
    }

    /// Sets the display transfer used to compensate the optical weight of grayscale text edges.
    /// `Linear` is the default. Use `Srgb` for linear blending presented through an sRGB display
    /// transfer. When the root blends in software sRGB, the root and its layers use the
    /// unwarped edge weights. HDR white scale is configured separately.
    /// Set this before recording the pass, including [`WgpuUiRenderer::prepare_layers`].
    pub fn set_glyph_display_transfer(&mut self, transfer: ColorTransfer) {
        self.glyph_display_transfer = transfer;
    }
}

/// Device-shared pipelines, glyph atlas, textures, and custom materials.
#[derive(Debug)]
pub struct WgpuUiRenderer {
    device: wgpu::Device,
    adapter: wgpu::Adapter,
    capabilities: RendererCapabilities,
    id: Arc<()>,
    frame_layout: wgpu::BindGroupLayout,
    textures_layout: wgpu::BindGroupLayout,
    samplers: FxHashMap<TextureSamplerDesc, wgpu::Sampler>,
    shaders: BuiltinShaders,
    pipelines: FxHashMap<PassTargetKey, PipelineSet>,
    layer_pipelines: FxHashMap<(PassTargetKey, BlendMode, bool), LayerBlendPipelines>,
    backdrop_pipelines: Option<Box<BackdropPipelines>>,
    admission_limits: GpuAdmissionLimits,
    admission_geometry: Geometry,
    admission_revisions: ResourceRevisions,
    textures: FxHashMap<TextureId, Arc<TextureSlot>>,
    material_names: FxHashMap<Box<str>, MaterialId>,
    materials: FxHashMap<(MaterialId, PassTargetKey), Arc<Material>>,
    atlas: GlyphAtlas,
    gamma: GammaParams,
    registration_serial: u64,
    next_material_id: u32,
    pipeline_owners: FxHashMap<PassTargetKey, Arc<()>>,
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
        let linear = TextureSamplerDesc::LINEAR.create(device);
        let shaders = BuiltinShaders::new(device, &frame_layout, &textures_layout);
        let atlas = GlyphAtlas::new(&textures_layout, &linear);
        let mut samplers = FxHashMap::default();
        samplers.insert(TextureSamplerDesc::LINEAR, linear);
        Ok(Self {
            device: device.clone(),
            adapter: adapter.clone(),
            capabilities,
            id: Arc::new(()),
            frame_layout,
            textures_layout,
            samplers,
            shaders,
            pipelines: FxHashMap::default(),
            layer_pipelines: FxHashMap::default(),
            backdrop_pipelines: None,
            admission_limits: GpuAdmissionLimits::default(),
            admission_geometry: Geometry::default(),
            admission_revisions: ResourceRevisions::default(),
            textures: FxHashMap::default(),
            material_names: FxHashMap::default(),
            materials: FxHashMap::default(),
            atlas,
            gamma: GammaParams::default(),
            registration_serial: 0,
            next_material_id: 1,
            pipeline_owners: FxHashMap::default(),
        })
    }

    /// Sets the limits used to admit subsequent preparations on this renderer.
    /// A rejected preparation leaves the last admitted pass available for recording.
    pub fn set_gpu_admission_limits(&mut self, limits: GpuAdmissionLimits) {
        self.admission_limits = limits;
    }

    pub fn create_pass_state(&self) -> UiPassState {
        UiPassState {
            renderer_id: Arc::clone(&self.id),
            frame_buffers: FrameBuffers::new(&self.device),
            uniforms: Mutex::default(),
            geometry: Geometry::default(),
            resources: Vec::new(),
            revisions: ResourceRevisions::default(),
            pipeline_pins: [None, None],
            glyph_pins: self.atlas.empty_pins(),
            backdrop: None,
            layers: None,
            prepared: None,
            last_stats: FrameStats::default(),
            hdr_white_scale: 1.0,
            target_encoding: ColorTransfer::Linear,
            glyph_display_transfer: ColorTransfer::Linear,
        }
    }

    /// Tunes monochrome glyph coverage without reuploading glyphs or instances.
    /// Set this before recording, including [`Self::prepare_layers`].
    pub fn set_gamma(&mut self, gamma: GammaParams) {
        if gamma.gamma.is_finite()
            && gamma.gamma > 0.0
            && gamma.contrast.is_finite()
            && gamma.contrast >= 0.0
            && gamma.gamma_ratios.into_iter().all(f32::is_finite)
        {
            self.gamma = gamma;
        }
    }

    /// Sets the page and texel-byte limits of the shared glyph and vector mask atlas.
    pub fn set_glyph_atlas_budget(&mut self, budget: GlyphAtlasBudget) {
        self.atlas.set_budget(budget);
    }

    /// Clears cached glyphs and invalidates prepare signatures.
    /// Previously prepared and recorded passes keep their pages.
    pub fn clear_glyph_atlas(&mut self) {
        self.atlas.clear();
    }

    /// Releases atlas pages with no prepared or in-flight glyph tiles.
    /// The next prepare also collects pages retired by a dropped pass state.
    pub fn reclaim_unused_glyph_pages(&mut self) -> usize {
        self.atlas.reclaim_unused_pages()
    }

    pub fn glyph_atlas_page_count(&self) -> usize {
        self.atlas.page_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_gamma_matches_the_gpui_table_and_rounds_to_tenths() {
        let tuning = GammaParams::from_gamma_and_contrast;
        let tuned = tuning(1.8, 0.5);
        let expected_ratios = [0.148_054_42, -0.894_594_5, 1.475_908, -0.324_668_23];
        for (actual, expected) in tuned.gamma_ratios.into_iter().zip(expected_ratios) {
            assert!((actual - expected).abs() < 1e-6);
        }
        assert_eq!(tuned.gamma, 1.8);
        assert_eq!(tuned.contrast, 0.5);
        assert_eq!(tuning(1.84, 0.5).gamma_ratios, tuned.gamma_ratios);
        assert_eq!(
            tuning(1.86, 0.5).gamma_ratios,
            tuning(1.9, 0.5).gamma_ratios
        );
        assert_eq!(tuning(0.5, 0.0), GammaParams::default());
        assert_eq!(tuning(8.0, 1.0), tuning(2.2, 1.0));
    }

    #[test]
    fn glyph_gamma_uses_neutral_invalid_components_and_calibrates_desktop_defaults() {
        for (gamma, contrast) in [
            (0.0, 0.0),
            (-1.0, 0.0),
            (f32::NAN, 0.0),
            (1.0, f32::INFINITY),
        ] {
            assert_eq!(
                GammaParams::from_gamma_and_contrast(gamma, contrast),
                GammaParams::default()
            );
        }
        assert_eq!(
            GammaParams::from_gamma_and_contrast(1.0, -0.5),
            GammaParams::default()
        );
        let identity = GammaParams::default();
        assert_eq!(
            (identity.gamma, identity.contrast, identity.gamma_ratios),
            (1.0, 0.0, [0.0; 4])
        );
        let platform = GammaParams::platform_default();
        #[cfg(target_os = "windows")]
        assert_eq!((platform.gamma, platform.contrast), (1.8, 0.5));
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert_eq!((platform.gamma, platform.contrast), (1.8, 1.0));
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        assert_eq!(platform, identity);
    }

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
        use super::{clip::GpuClip, instances::MaterialInstance, uniforms::Globals};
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
