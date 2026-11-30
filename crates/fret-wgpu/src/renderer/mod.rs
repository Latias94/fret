//! Extract → Prepare → Render backend for caller-owned wgpu passes.

mod backdrop;
mod clip;
mod geometry;
mod layers;
mod pipeline;
mod prepare;
mod quad_style;
mod record;
mod registry;
mod resources;
mod snap;
#[cfg(feature = "vello")]
mod texture_transaction;

use std::{
    hash::{Hash, Hasher},
    mem::size_of,
    sync::{Arc, Mutex},
};

use bytemuck::{Pod, Zeroable};
use fret_render::{
    BatchBreakCounts, BlendMode, ColorTransfer, DrawListCacheKey, MaterialId, TextureId, UiSurface,
};
use rustc_hash::{FxHashMap, FxHashSet};
use thiserror::Error;

use crate::atlas::{GlyphAtlas, GlyphAtlasBudget, GlyphPins};
use crate::batch::{BatchKey, Batcher, Bounds, Pipeline};

pub use backdrop::BackdropSource;
use backdrop::{BackdropDraw, BackdropPipelines, BackdropState};
use clip::ClipState;
pub use fret_render::QUAD_SHADER_PRELUDE;
pub use layers::ISOLATED_LAYER_TARGET;
use layers::{LayerGeometry, LayerState};
use pipeline::{BuiltinShaders, LayerBlendPipelines, PipelineSet};
pub use prepare::{InstanceUpload, StagingUploadToken};
pub(crate) use resources::texture_binding;
pub use resources::{ExternalTextureDesc, TextureLease, TextureSamplerDesc};
use resources::{Globals, TextureSlot, Uniforms, buffer_layout, instance_buffer, texture_layout};
pub use snap::ortho_projection;
use snap::{affine_xy, mul, transformed_bounds};
#[cfg(feature = "vello")]
pub use texture_transaction::TextureTransaction;

const IDENTITY: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];
type Matrix = [[f32; 4]; 4];

/// Storage-buffer ABI for procedural quad instances.
/// Custom material bytes occupy the first four `params` vectors (64 bytes).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Pod, Zeroable)]
pub struct QuadInstance {
    pub bounds: [f32; 4],
    /// Min and max corners of the axis-aligned surface-local clip.
    pub clip_rect: [f32; 4],
    pub params: [[f32; 4]; 5],
    /// Storage indices for the clip chain and the optional decoration, followed by reserved words.
    /// An index of zero represents an absent record.
    pub meta: [u32; 4],
}

/// Monochrome glyph coverage adjustment. Defaults preserve the rasterized mask.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GammaParams {
    pub gamma: f32,
    pub contrast: f32,
}

impl Default for GammaParams {
    fn default() -> Self {
        Self {
            gamma: 1.0,
            contrast: 0.0,
        }
    }
}

/// Attachment formats, depth comparison, and sample count of the caller's render pass.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct PassTargetKey {
    pub color_format: wgpu::TextureFormat,
    pub depth_format: Option<wgpu::TextureFormat>,
    /// Defaults to `LessEqual` with a depth attachment and is ignored without one.
    pub depth_compare: Option<wgpu::CompareFunction>,
    sample_count: u32,
}

impl PassTargetKey {
    pub const fn new(
        color_format: wgpu::TextureFormat,
        depth_format: Option<wgpu::TextureFormat>,
        sample_count: u32,
    ) -> Self {
        Self {
            color_format,
            depth_format,
            depth_compare: None,
            sample_count: if sample_count == 0 { 1 } else { sample_count },
        }
        .with_depth_compare(wgpu::CompareFunction::LessEqual)
    }

    pub const fn sample_count(self) -> u32 {
        self.sample_count
    }

    pub const fn with_color_format(mut self, format: wgpu::TextureFormat) -> Self {
        self.color_format = format;
        self
    }

    pub const fn with_depth_compare(mut self, compare: wgpu::CompareFunction) -> Self {
        self.depth_compare = if self.depth_format.is_some() {
            Some(compare)
        } else {
            None
        };
        self
    }

    /// Returns the comparison used by pipelines.
    pub const fn effective_depth_compare(self) -> Option<wgpu::CompareFunction> {
        match (self.depth_format, self.depth_compare) {
            (None, _) => None,
            (Some(_), None) => Some(wgpu::CompareFunction::LessEqual),
            (Some(_), compare) => compare,
        }
    }

    fn pipeline_key(
        self,
    ) -> (
        wgpu::TextureFormat,
        Option<wgpu::TextureFormat>,
        Option<wgpu::CompareFunction>,
        u32,
    ) {
        (
            self.color_format,
            self.depth_format,
            self.effective_depth_compare(),
            self.sample_count,
        )
    }
}

impl PartialEq for PassTargetKey {
    fn eq(&self, other: &Self) -> bool {
        self.pipeline_key() == other.pipeline_key()
    }
}

impl Eq for PassTargetKey {}

impl Hash for PassTargetKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.pipeline_key().hash(state);
    }
}

/// Pipeline and batching contract for one target of a named custom material.
#[derive(Debug)]
pub struct MaterialDesc<'a> {
    pub target: PassTargetKey,
    pub pipeline: wgpu::RenderPipeline,
    /// The fragment shader applies `clip_coverage`. Required for shaped clips and world space.
    pub shader_clipped: bool,
    /// Four-vertex draws can share a batch. Other vertex counts always preserve paint order.
    pub batchable: bool,
    /// Optional caller layout at group 2. Set its binding with `set_material_bind_group`.
    pub extra_layout: Option<&'a wgpu::BindGroupLayout>,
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
    #[error("custom material {0:?} is not registered for this pass target")]
    MissingMaterial(MaterialId),
    #[error("custom material {0:?} requires a bind group at group 2")]
    MissingMaterialBindGroup(MaterialId),
    #[error("world-space material {0:?} must apply shader clipping")]
    WorldMaterialRequiresShaderClip(MaterialId),
    #[error("material {0:?} must apply shader clipping inside a shaped clip")]
    ShapedMaterialRequiresShaderClip(MaterialId),
    #[error("glyph run is outside the draw list glyph buffer")]
    InvalidGlyphRange,
    #[error("quad decoration is outside the draw list decoration buffer")]
    InvalidDecoration,
    #[error("font {0} could not be resolved for glyph rasterization")]
    MissingFont(u32),
    #[error("font {0} contains invalid face data")]
    InvalidFont(u32),
    #[error("glyph atlas budget cannot accommodate the tile while live pages are pinned")]
    GlyphAtlasFull,
    #[error("the frame's instance data exceeds the device storage binding limit")]
    InstanceBufferFull,
    #[error("the queue could not stage the instance upload")]
    InstanceUploadFailed,
    #[error("the staging upload must be submitted before drawing this pass state")]
    StagingUploadNotSubmitted,
    #[error("surface size and scale must be finite and positive")]
    InvalidSurface,
    #[error("attachment extent must be nonzero and within the device's 2D texture limit")]
    InvalidAttachmentExtent,
    #[error("color format {0:?} does not support premultiplied blending on this device")]
    UnsupportedColorFormat(wgpu::TextureFormat),
    #[error("pass state belongs to a different renderer")]
    ForeignPassState,
    #[error("backdrop blur requires a single-sampled screen color attachment with no depth")]
    UnsupportedBackdropTarget,
    #[error(
        "backdrop source must be a copyable single-sampled 2D texture matching the pass extent and format"
    )]
    InvalidBackdropSource,
    #[error("record prepare_layers before rendering a frame with isolated layers or backdrop blur")]
    LayersNotPrepared,
    #[error("a world-space surface requires an explicit projection")]
    ProjectionRequired,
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
    extra_layout: Option<wgpu::BindGroupLayout>,
    extra_group: Mutex<Option<wgpu::BindGroup>>,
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
    transform_stack: Vec<usize>,
    transforms: Vec<Matrix>,
    transform_ids: FxHashMap<[u32; 16], usize>,
    layers: LayerGeometry,
    backdrops: Vec<BackdropDraw>,
    batcher: Batcher,
    instances: Vec<QuadInstance>,
    auxiliary: Vec<QuadInstance>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PrepareSignature {
    draw_list: DrawListCacheKey,
    logical_size: (f32, f32),
    scale: f32,
    world_space: bool,
    snap_screen: bool,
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
}

impl PreparedPass {
    fn world_from_pixels(&self) -> Option<Matrix> {
        let UiSurface::WorldSpace3D {
            width,
            height,
            pixels_per_unit,
            model_matrix,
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
    instances_buffer: wgpu::Buffer,
    instances_binding: wgpu::BindGroup,
    uniforms: Mutex<Uniforms>,
    geometry: Geometry,
    resources: Vec<BatchResources>,
    revisions: ResourceRevisions,
    glyph_pins: Arc<GlyphPins>,
    backdrop: Option<Box<BackdropState>>,
    layers: Option<Box<LayerState>>,
    prepared: Option<PreparedPass>,
    last_stats: FrameStats,
    hdr_white_scale: f32,
    target_encoding: ColorTransfer,
}

impl Drop for UiPassState {
    fn drop(&mut self) {
        self.glyph_pins.retire();
    }
}

impl UiPassState {
    /// Number of backdrop captures required by the current screen pass.
    pub fn backdrop_count(&self) -> usize {
        self.backdrop
            .as_ref()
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
}

/// Device-shared pipelines, glyph atlas, textures, and custom materials.
#[derive(Debug)]
pub struct WgpuUiRenderer {
    device: wgpu::Device,
    id: Arc<()>,
    gamma: GammaParams,
    uniform_layout: wgpu::BindGroupLayout,
    instance_layout: wgpu::BindGroupLayout,
    textures_layout: wgpu::BindGroupLayout,
    samplers: FxHashMap<TextureSamplerDesc, wgpu::Sampler>,
    shaders: BuiltinShaders,
    pipelines: FxHashMap<PassTargetKey, PipelineSet>,
    layer_pipelines: FxHashMap<(PassTargetKey, BlendMode), LayerBlendPipelines>,
    backdrop_pipelines: Option<Box<BackdropPipelines>>,
    textures: FxHashMap<TextureId, Arc<TextureSlot>>,
    material_names: FxHashMap<Box<str>, MaterialId>,
    materials: FxHashMap<(MaterialId, PassTargetKey), Arc<Material>>,
    atlas: GlyphAtlas,
    registration_serial: u64,
}

impl WgpuUiRenderer {
    pub fn new(device: &wgpu::Device) -> Self {
        let uniform_layout = buffer_layout(
            device,
            wgpu::BufferBindingType::Uniform,
            size_of::<Globals>(),
        );
        let instance_layout = buffer_layout(
            device,
            wgpu::BufferBindingType::Storage { read_only: true },
            size_of::<QuadInstance>(),
        );
        let textures_layout = texture_layout(device);
        let linear = TextureSamplerDesc::LINEAR.create(device);
        let shaders = BuiltinShaders::new(
            device,
            [&uniform_layout, &instance_layout, &textures_layout],
        );
        let atlas = GlyphAtlas::new(&textures_layout, &linear);
        let mut samplers = FxHashMap::default();
        samplers.insert(TextureSamplerDesc::LINEAR, linear);
        Self {
            device: device.clone(),
            id: Arc::new(()),
            gamma: GammaParams::default(),
            uniform_layout,
            instance_layout,
            textures_layout,
            samplers,
            shaders,
            pipelines: FxHashMap::default(),
            layer_pipelines: FxHashMap::default(),
            backdrop_pipelines: None,
            textures: FxHashMap::default(),
            material_names: FxHashMap::default(),
            materials: FxHashMap::default(),
            atlas,
            registration_serial: 0,
        }
    }

    pub fn create_pass_state(&self) -> UiPassState {
        let (instances_buffer, instances_binding) = instance_buffer(
            &self.device,
            &self.instance_layout,
            size_of::<QuadInstance>() as u64,
        );
        UiPassState {
            renderer_id: Arc::clone(&self.id),
            instances_buffer,
            instances_binding,
            uniforms: Mutex::default(),
            geometry: Geometry::default(),
            resources: Vec::new(),
            revisions: ResourceRevisions::default(),
            glyph_pins: self.atlas.empty_pins(),
            backdrop: None,
            layers: None,
            prepared: None,
            last_stats: FrameStats::default(),
            hdr_white_scale: 1.0,
            target_encoding: ColorTransfer::Linear,
        }
    }

    pub fn set_gamma(&mut self, gamma: GammaParams) {
        if gamma.gamma.is_finite() && gamma.gamma > 0.0 && gamma.contrast.is_finite() {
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
    fn ortho_projection_maps_screen_corners_to_ndc() {
        let m = ortho_projection(800.0, 600.0);
        assert_eq!(m[3][0], -1.0);
        assert_eq!(m[3][1], 1.0);
        assert!((m[0][0] * 800.0 + m[3][0] - 1.0).abs() < 1e-6);
        assert!((m[1][1] * 600.0 + m[3][1] + 1.0).abs() < 1e-6);
    }

    #[test]
    fn instance_layout_matches_wgsl_vec4_stride() {
        assert_eq!(size_of::<QuadInstance>(), 128);
        assert_eq!(std::mem::offset_of!(QuadInstance, params), 32);
        assert_eq!(std::mem::offset_of!(QuadInstance, meta), 112);
        assert_eq!(size_of::<Globals>(), 176);
        assert_eq!(std::mem::offset_of!(Globals, attachment_size), 96);
        assert_eq!(std::mem::offset_of!(Globals, local_transform), 112);
    }
}
