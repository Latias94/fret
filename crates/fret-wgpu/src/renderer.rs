//! Extract → Prepare → Render backend for caller-owned wgpu passes.

mod backdrop;
mod clip;
mod quad_style;
mod resources;

use std::{
    cell::Cell,
    hash::{Hash, Hasher},
    mem::size_of,
    num::NonZeroU64,
    sync::{Arc, Mutex, PoisonError},
};

use bytemuck::{Pod, Zeroable};
use fret_render::{
    BatchBreakCounts, ColorTransfer, DrawCmd, DrawList, DrawListCacheKey, FontResolver, FontSource,
    MaterialId, NineSliceInsets, Rect, TextureId, UiSurface, font_resolver,
};
use rustc_hash::{FxHashMap, FxHashSet};
use thiserror::Error;

use crate::atlas::{GlyphAtlas, GlyphPins, GlyphRaster, MAX_GLYPH_Q4};
use crate::batch::{BatchBreak, BatchKey, Batcher, Bounds, Pipeline};

use clip::ClipState;
pub(crate) use resources::texture_binding;
use resources::{
    BuiltinShaders, Globals, PipelineSet, TextureBinding, TextureSlot, Uniforms, buffer_layout,
    instance_buffer, texture_layout,
};
pub use resources::{ExternalTextureDesc, QUAD_SHADER_PRELUDE, TextureLease, TextureSamplerDesc};

pub use backdrop::BackdropSource;
use backdrop::BackdropState;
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
    #[error("draw list contains unbalanced PushClip/PopClip or PushTransform/PopTransform")]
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
    #[error("font {0} could not be resolved for glyph rasterization")]
    MissingFont(u32),
    #[error("font {0} contains invalid face data")]
    InvalidFont(u32),
    #[error("the frame's instance data exceeds the device storage binding limit")]
    InstanceBufferFull,
    #[error("the queue could not stage the instance upload")]
    InstanceUploadFailed,
    #[error("the staging upload must be submitted before drawing this pass state")]
    StagingUploadNotSubmitted,
    #[error("surface size and scale must be finite and positive")]
    InvalidSurface,
    #[error("pass state belongs to a different renderer")]
    ForeignPassState,
    #[error("backdrop blur requires a single-sampled screen color attachment with no depth")]
    UnsupportedBackdropTarget,
    #[error(
        "backdrop source must be a copyable single-sampled 2D texture matching the pass extent and format"
    )]
    InvalidBackdropSource,
    #[error("record prepare_backdrop before rendering an overlay with backdrop blur")]
    BackdropNotPrepared,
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

/// Reusable staging resources owned by the caller.
/// Finish the belt before submitting the encoder and recall it after submission.
#[derive(Debug)]
pub struct InstanceUpload<'a> {
    pub queue: &'a wgpu::Queue,
    pub encoder: &'a mut wgpu::CommandEncoder,
    pub belt: &'a mut wgpu::util::StagingBelt,
}

/// A prepared frame awaiting acknowledgement of its staging submission.
/// To abandon the frame, drop the token and discard the upload encoder. The pass state
/// must be prepared again before it can draw.
#[derive(Debug)]
#[must_use = "submit the upload encoder and acknowledge its submission"]
pub struct StagingUploadToken<'a> {
    state: &'a mut UiPassState,
}

impl StagingUploadToken<'_> {
    pub fn stats(&self) -> FrameStats {
        self.state.last_stats()
    }

    /// Acknowledges the caller's submission of the encoder containing the upload.
    pub fn submitted(self, _submission: &wgpu::SubmissionIndex) {
        if let Some(frame) = &mut self.state.prepared {
            frame.awaiting_staging_submission = false;
        }
    }
}

/// Computes a top-left orthographic matrix for `ScreenOverlay` and `Offscreen` surfaces.
pub fn ortho_projection(width: f32, height: f32) -> Matrix {
    let w = width.max(1.0);
    let h = height.max(1.0);
    [
        [2.0 / w, 0.0, 0.0, 0.0],
        [0.0, -2.0 / h, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 1.0],
    ]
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
    Custom(Arc<Material>),
}

#[derive(Debug, Default)]
struct ResourceRevisions {
    textures: FxHashSet<(TextureId, u64)>,
    materials: FxHashSet<(MaterialId, u64)>,
}

#[derive(Debug, Default)]
struct Geometry {
    clips: Vec<ClipState>,
    transform_stack: Vec<usize>,
    transforms: Vec<Matrix>,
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
        self.backdrop.as_ref().map_or(0, |backdrop| backdrop.count)
    }

    pub fn last_stats(&self) -> FrameStats {
        self.last_stats
    }

    /// Sets the multiplier for linear RGB on `Rgba16Float` targets. Alpha is unchanged.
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

    /// Registers or replaces a filterable 2D view for a viewport or sprite atlas.
    pub fn register_external_texture(&mut self, id: TextureId, desc: ExternalTextureDesc) {
        let flags = desc.sample_flags();
        let sampler = self
            .samplers
            .entry(desc.sampler)
            .or_insert_with(|| desc.sampler.create(&self.device));
        let binding = TextureBinding {
            group: texture_binding(&self.device, &self.textures_layout, sampler, &desc.view),
            owner: desc.owner,
        };
        if let Some(slot) = self.textures.get(&id).filter(|slot| slot.flags == flags) {
            let old = {
                let mut current = slot.binding.lock().unwrap_or_else(PoisonError::into_inner);
                std::mem::replace(&mut *current, binding)
            };
            drop(old);
        } else {
            let revision = self.next_registration();
            self.textures.insert(
                id,
                Arc::new(TextureSlot {
                    revision,
                    flags,
                    binding: Mutex::new(binding),
                }),
            );
        }
    }

    /// Replaces a registered view. A view or sampler update reaches prepared states that share
    /// the current registration. Changing transfer or alpha starts a new binding for future
    /// prepares because those modes are part of the instance data.
    #[must_use]
    pub fn update_external_texture(&mut self, id: TextureId, desc: ExternalTextureDesc) -> bool {
        if !self.textures.contains_key(&id) {
            return false;
        }
        self.register_external_texture(id, desc);
        true
    }

    /// Removes the registry entry. Previously prepared states may still draw it.
    #[must_use]
    pub fn unregister_external_texture(&mut self, id: TextureId) -> bool {
        self.textures.remove(&id).is_some()
    }

    pub fn external_texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Returns the globals and instance layouts used by custom material pipelines.
    /// Both layouts use binding zero. [`QUAD_SHADER_PRELUDE`] provides the WGSL ABI.
    pub fn material_layouts(&self) -> [&wgpu::BindGroupLayout; 2] {
        [&self.uniform_layout, &self.instance_layout]
    }

    /// Looks up the stable ID assigned to a material name by this renderer.
    pub fn material_id(&self, name: &str) -> Option<MaterialId> {
        self.material_names.get(name).copied()
    }

    /// Registers a custom pipeline for a name such as `@pkg/name` and one pass target.
    /// The same name returns the same ID across targets and pipeline replacements.
    pub fn register_material(&mut self, name: &str, desc: MaterialDesc<'_>) -> MaterialId {
        let id = if let Some(&id) = self.material_names.get(name) {
            id
        } else {
            let id = MaterialId(self.material_names.len() as u32);
            self.material_names.insert(name.into(), id);
            id
        };
        let key = (id, desc.target);
        let extra_layout = desc.extra_layout.cloned();
        let extra_group = self
            .materials
            .get(&key)
            .filter(|material| material.extra_layout == extra_layout)
            .and_then(|material| {
                material
                    .extra_group
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            });
        let revision = self.next_registration();
        self.materials.insert(
            key,
            Arc::new(Material {
                revision,
                pipeline: desc.pipeline,
                shader_clipped: desc.shader_clipped,
                batchable: desc.batchable,
                extra_layout,
                extra_group: Mutex::new(extra_group),
            }),
        );
        id
    }

    /// Sets the group 2 binding for a material target whose descriptor supplied an extra layout.
    #[must_use]
    pub fn set_material_bind_group(
        &mut self,
        id: MaterialId,
        target: PassTargetKey,
        bind_group: wgpu::BindGroup,
    ) -> bool {
        let Some(material) = self
            .materials
            .get(&(id, target))
            .filter(|m| m.extra_layout.is_some())
        else {
            return false;
        };
        *material
            .extra_group
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(bind_group);
        true
    }

    #[must_use]
    pub fn unregister_material(&mut self, id: MaterialId) -> bool {
        let count = self.materials.len();
        self.materials
            .retain(|(registered, _), _| *registered != id);
        self.materials.len() != count
    }

    fn next_registration(&mut self) -> u64 {
        self.registration_serial = self
            .registration_serial
            .checked_add(1)
            .expect("resource revisions exhausted");
        self.registration_serial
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

    /// Prepares one frame using already cached glyphs, if any.
    pub fn prepare(
        &mut self,
        state: &mut UiPassState,
        queue: &wgpu::Queue,
        draw_list: &DrawList,
        target: PassTargetKey,
        surface: UiSurface,
    ) -> Result<FrameStats, RenderError> {
        self.prepare_with_resolver(
            state,
            queue,
            draw_list,
            target,
            surface,
            &font_resolver(|_| None),
        )
    }

    /// Prepares a frame, querying the caller's font cache on glyph atlas misses.
    /// Each local font ID identifies a face, variations, and synthesis within the draw list's
    /// [`DrawList::font_scope`]. Re-extract the list after changing its font database.
    pub fn prepare_with_resolver(
        &mut self,
        state: &mut UiPassState,
        queue: &wgpu::Queue,
        draw_list: &DrawList,
        target: PassTargetKey,
        surface: UiSurface,
        fonts: &impl FontResolver,
    ) -> Result<FrameStats, RenderError> {
        self.prepare_frame(
            state,
            queue,
            draw_list,
            (target, surface),
            fonts,
            |buffer, size, instances, permutation| {
                let mut upload = queue
                    .write_buffer_with(buffer, 0, size)
                    .ok_or(RenderError::InstanceUploadFailed)?;
                write_instances(upload.slice(..), instances, permutation);
                Ok(())
            },
        )
    }

    /// Prepares a frame and returns the draw boundaries in recording order.
    pub fn prepare_with_trace<'state>(
        &mut self,
        state: &'state mut UiPassState,
        queue: &wgpu::Queue,
        draw_list: &DrawList,
        target: PassTargetKey,
        surface: UiSurface,
        fonts: &impl FontResolver,
    ) -> Result<(FrameStats, impl Iterator<Item = BatchBreak> + 'state), RenderError> {
        let stats = self.prepare_with_resolver(state, queue, draw_list, target, surface, fonts)?;
        Ok((stats, state.geometry.batcher.trace()))
    }

    /// Records the instance upload into the caller's encoder.
    /// Submit that encoder and call [`StagingUploadToken::submitted`] before recording a draw.
    pub fn prepare_with_staging<'state>(
        &mut self,
        state: &'state mut UiPassState,
        draw_list: &DrawList,
        target: PassTargetKey,
        surface: UiSurface,
        fonts: &impl FontResolver,
        upload: InstanceUpload<'_>,
    ) -> Result<StagingUploadToken<'state>, RenderError> {
        self.prepare_frame(
            state,
            upload.queue,
            draw_list,
            (target, surface),
            fonts,
            |buffer, size, instances, permutation| {
                let mut view = upload.belt.write_buffer(upload.encoder, buffer, 0, size);
                write_instances(view.slice(..), instances, permutation);
                Ok(())
            },
        )?;
        if let Some(frame) = &mut state.prepared {
            frame.awaiting_staging_submission = true;
        }
        Ok(StagingUploadToken { state })
    }

    fn prepare_frame(
        &mut self,
        state: &mut UiPassState,
        queue: &wgpu::Queue,
        list: &DrawList,
        (target, surface): (PassTargetKey, UiSurface),
        fonts: &impl FontResolver,
        upload: impl FnOnce(
            &wgpu::Buffer,
            NonZeroU64,
            &[QuadInstance],
            &[u32],
        ) -> Result<(), RenderError>,
    ) -> Result<FrameStats, RenderError> {
        if !Arc::ptr_eq(&state.renderer_id, &self.id) {
            return Err(RenderError::ForeignPassState);
        }
        self.atlas.collect_retired_pages();
        let signature = PrepareSignature {
            draw_list: list.cache_key(),
            logical_size: surface.logical_size(),
            scale: surface.scale_factor(),
            world_space: matches!(surface, UiSurface::WorldSpace3D { .. }),
            snap_screen: matches!(surface, UiSurface::ScreenOverlay { .. }),
            target,
        };
        let (width, height) = signature.logical_size;
        let viewport_size = [width * signature.scale, height * signature.scale];
        let atlas_revision = self.atlas.revision();
        let world_scale = match surface {
            UiSurface::WorldSpace3D {
                pixels_per_unit, ..
            } => pixels_per_unit,
            _ => 1.0,
        };
        if !viewport_size
            .into_iter()
            .chain([signature.scale, world_scale])
            .all(|value| value.is_finite() && value > 0.0)
        {
            state.prepared = None;
            state.last_stats = FrameStats::default();
            state.resources.clear();
            state.glyph_pins.retire();
            state.glyph_pins = self.atlas.empty_pins();
            return Err(RenderError::InvalidSurface);
        }
        if let Some(frame) = state.prepared.as_mut().filter(|frame| {
            !frame.awaiting_staging_submission
                && !frame.unresolved_font
                && frame.queue == *queue
                && frame.signature == signature
                && (!frame.consulted_atlas || frame.atlas_revision == atlas_revision)
                && self.resources_current(&state.revisions, target)
        }) {
            frame.surface = surface;
            state.last_stats.instance_upload_bytes = 0;
            state.last_stats.atlas_upload_bytes = 0;
            return Ok(state.last_stats);
        }
        state.prepared = None;
        state.last_stats = FrameStats::default();
        state.resources.clear();
        state.revisions.textures.clear();
        state.revisions.materials.clear();
        self.atlas.begin_frame();
        let mut pass = PreparedPass {
            queue: queue.clone(),
            signature,
            surface,
            atlas_revision,
            consulted_atlas: false,
            awaiting_staging_submission: false,
            unresolved_font: false,
            viewport_size,
            pixel_extent: viewport_size.map(|size| size.floor() as u32),
        };
        // Recorded passes keep the old pin set until their GPU work completes.
        if Arc::get_mut(&mut state.glyph_pins).is_none() {
            state.glyph_pins.retire();
            state.glyph_pins = self.atlas.empty_pins();
        }
        let pins = &mut Arc::get_mut(&mut state.glyph_pins)
            .expect("unique frame glyph pins")
            .pages;
        pins.clear();
        let unresolved_font = Cell::new(false);
        let resolve = |id| {
            let source = fonts.resolve_font(id);
            if source.is_none() {
                unresolved_font.set(true);
            }
            source
        };
        let geometry = &mut state.geometry;
        let mut stats = self
            .collect(
                geometry,
                list,
                &mut pass,
                &mut state.revisions,
                &resolve,
                pins,
            )
            .inspect_err(|_| {
                geometry.batcher.invalidate();
                pins.clear();
            })?;
        geometry.batcher.finish();
        stats.draw_calls = geometry.batcher.batches.len() as u32;
        stats.batch_breaks = geometry.batcher.breaks;
        geometry.append_auxiliary();
        let size = (geometry.instances.len() * size_of::<QuadInstance>()) as u64;
        let limits = self.device.limits();
        let limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        if size > limit {
            pins.clear();
            return Err(RenderError::InstanceBufferFull);
        }
        if size > state.instances_buffer.size() {
            (state.instances_buffer, state.instances_binding) = instance_buffer(
                &self.device,
                &self.instance_layout,
                size.next_power_of_two().min(limit),
            );
        }
        if let Some(size) = NonZeroU64::new(size) {
            upload(
                &state.instances_buffer,
                size,
                &geometry.instances,
                &geometry.batcher.permutation,
            )
            .inspect_err(|_| pins.clear())?;
        }
        pass.unresolved_font = unresolved_font.get();
        stats.instance_upload_bytes = size;
        stats.atlas_upload_bytes = self.atlas.flush(queue);
        self.pipelines
            .entry(target)
            .or_insert_with(|| self.shaders.pipelines(&self.device, target));
        let mut backdrop_ct = 0;
        for batch in &geometry.batcher.batches {
            let resources = match batch.key.pipeline {
                Pipeline::Quad => BatchResources::Quad,
                Pipeline::Glyph(page) => BatchResources::Glyph(self.atlas.binding(page).clone()),
                Pipeline::Sprite(id) | Pipeline::External(id) => {
                    let id = TextureId(id);
                    let slot = Arc::clone(&self.textures[&id]);
                    if matches!(batch.key.pipeline, Pipeline::Sprite(_)) {
                        BatchResources::Sprite(slot)
                    } else {
                        BatchResources::External(slot)
                    }
                }
                Pipeline::Backdrop(id) => {
                    backdrop_ct += 1;
                    BatchResources::Backdrop(id as usize)
                }
                Pipeline::Custom(id) => {
                    let id = MaterialId(id);
                    let material = Arc::clone(&self.materials[&(id, target)]);
                    BatchResources::Custom(material)
                }
            };
            state.resources.push(resources);
        }
        state
            .uniforms
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .truncate(geometry.transforms.len());
        if backdrop_ct == 0 {
            state.backdrop = None;
        } else {
            let backdrop = state.backdrop.get_or_insert_with(Box::default);
            backdrop.resize(backdrop_ct);
        }
        state.prepared = Some(pass);
        state.last_stats = stats;
        Ok(stats)
    }

    fn resources_current(&self, revisions: &ResourceRevisions, target: PassTargetKey) -> bool {
        revisions.textures.iter().all(|(id, revision)| {
            self.textures
                .get(id)
                .is_some_and(|slot| slot.revision == *revision)
        }) && revisions.materials.iter().all(|(id, revision)| {
            self.materials
                .get(&(*id, target))
                .is_some_and(|material| material.revision == *revision)
        })
    }

    fn collect<'a>(
        &mut self,
        geometry: &mut Geometry,
        list: &DrawList,
        pass: &mut PreparedPass,
        revisions: &mut ResourceRevisions,
        fonts: &impl Fn(u32) -> Option<FontSource<'a>>,
        pins: &mut Vec<Arc<()>>,
    ) -> Result<FrameStats, RenderError> {
        let (width, height) = pass.signature.logical_size;
        let scale = pass.signature.scale;
        let mut stats = FrameStats::default();
        geometry.batcher.begin();
        geometry.instances.clear();
        geometry.auxiliary.clear();
        geometry.clips.clear();
        geometry.transforms.clear();
        geometry.transforms.push(IDENTITY);
        geometry.transform_stack.clear();
        let font_scope = list.font_scope();
        let mut backdrop_count = 0;
        let mut transform = 0;
        let surface_clip = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, width, height)));
        let mut clip = surface_clip;
        let mut raster = glyph_raster(scale, IDENTITY);
        for cmd in list.commands() {
            match *cmd {
                DrawCmd::SdfQuad {
                    mut bounds,
                    fill,
                    border_color,
                    mut border_width,
                    corners,
                    shadow_blur,
                    mut decoration,
                    opacity,
                } => {
                    if pass.signature.snap_screen && transform == 0 {
                        (bounds, border_width) = snap_quad(bounds, border_width, scale);
                    }
                    if decoration.ring_width > 0.0
                        && decoration.ring_color.a > 0.0
                        && geometry
                            .clipped_bounds(Bounds::from_rect(bounds), clip, transform)
                            .is_none()
                    {
                        decoration.ring_color = fret_render::Color::TRANSPARENT;
                    }
                    let style = quad_style::pack_quad_style(
                        fill,
                        border_color,
                        border_width,
                        corners,
                        shadow_blur,
                        opacity,
                        decoration,
                    );
                    let cull_clip = if style.has_ring() { surface_clip } else { clip };
                    if let Some(visible) = style
                        .padded_bounds(bounds, scale)
                        .and_then(|visual| geometry.clipped_bounds(visual, cull_clip, transform))
                    {
                        geometry.push_visible(
                            BatchKey::quad(Pipeline::Quad, transform),
                            bounds,
                            style.params,
                            clip,
                            visible,
                        );
                        if let Some(decoration) = style.decoration {
                            geometry.decorate(decoration);
                        }
                        stats.quad_instances += 1;
                    }
                }
                DrawCmd::BackdropBlur {
                    bounds,
                    corners,
                    radius,
                } => {
                    if pass.signature.snap_screen && radius.is_finite() && radius > 0.0 {
                        let id = backdrop_count;
                        let params = [
                            [1.0; 4],
                            [0.0; 4],
                            [0.0, radius.min(256.0), 0.0, 0.0],
                            [0.0; 4],
                            [0.0; 4],
                        ];
                        let clip = geometry.texture_clip(clip, bounds, corners, transform);
                        if geometry.push(
                            BatchKey::quad(Pipeline::Backdrop(id), transform),
                            bounds,
                            0.0,
                            params,
                            clip,
                        ) {
                            backdrop_count += 1;
                        }
                    }
                }
                DrawCmd::Sprite {
                    bounds,
                    texture,
                    uv,
                    tint,
                    corners,
                    nine_slice,
                } => {
                    let flags = self.texture_flags(texture, revisions)?;
                    let insets = nine_slice.unwrap_or_default();
                    let inset_scale = if insets.inset_scale.is_finite() && insets.inset_scale > 0.0
                    {
                        insets.inset_scale
                    } else {
                        1.0
                    };
                    let params = [
                        tint.to_array(),
                        [uv.u0, uv.v0, uv.u1, uv.v1],
                        [insets.left, insets.right, insets.top, insets.bottom],
                        [flags, inset_scale, 0.0, 0.0],
                        [0.0; 4],
                    ];
                    let clip = geometry.texture_clip(clip, bounds, corners, transform);
                    stats.sprite_instances += u32::from(geometry.push(
                        BatchKey::quad(Pipeline::Sprite(texture.0), transform),
                        bounds,
                        0.0,
                        params,
                        clip,
                    ));
                }
                DrawCmd::ExternalTexture {
                    bounds,
                    texture,
                    uv,
                    tint,
                    corners,
                } => {
                    let flags = self.texture_flags(texture, revisions)?;
                    let params = [
                        tint.to_array(),
                        [uv.u0, uv.v0, uv.u1, uv.v1],
                        [flags, 0.0, 0.0, 0.0],
                        [0.0; 4],
                        [0.0; 4],
                    ];
                    let clip = geometry.texture_clip(clip, bounds, corners, transform);
                    stats.external_textures += u32::from(geometry.push(
                        BatchKey::quad(Pipeline::External(texture.0), transform),
                        bounds,
                        0.0,
                        params,
                        clip,
                    ));
                }
                DrawCmd::GlyphRun { source, color } => {
                    let color = color.to_array();
                    let clipped_bounds = |geometry: &Geometry, bounds| {
                        geometry.clipped_bounds(Bounds::from_rect(bounds), clip, transform)
                    };
                    let mut emit = |geometry: &mut Geometry,
                                    tile: Option<crate::atlas::Tile>,
                                    clipped: Option<Bounds>| {
                        if let (Some(tile), Some(clipped)) = (tile, clipped) {
                            let params = [
                                color,
                                tile.uv,
                                [f32::from(u8::from(tile.color)), 0.0, 0.0, 0.0],
                                [0.0; 4],
                                [0.0; 4],
                            ];
                            geometry.push_visible(
                                BatchKey::quad(Pipeline::Glyph(tile.page), transform),
                                tile.bounds,
                                params,
                                clip,
                                clipped,
                            );
                            stats.glyph_instances += 1;
                        }
                    };
                    match source {
                        fret_render::GlyphRunSource::Text { start, count } => {
                            let start = start as usize;
                            let glyphs = list
                                .glyphs()
                                .get(start..start.saturating_add(count as usize))
                                .ok_or(RenderError::InvalidGlyphRange)?;
                            pass.consulted_atlas |= !glyphs.is_empty();
                            if clip.rect.is_empty() {
                                continue;
                            }
                            for &glyph in glyphs {
                                let mut clipped = None;
                                let tile = self.atlas.tile(
                                    &self.device,
                                    (font_scope, glyph),
                                    raster,
                                    fonts,
                                    pins,
                                    |bounds| {
                                        clipped = clipped_bounds(geometry, bounds);
                                        clipped.is_some()
                                    },
                                )?;
                                emit(geometry, tile, clipped);
                            }
                        }
                        fret_render::GlyphRunSource::Icon { index, bounds } => {
                            let icon = list
                                .icons()
                                .get(index as usize)
                                .ok_or(RenderError::InvalidGlyphRange)?;
                            pass.consulted_atlas = true;
                            if clip.rect.is_empty() {
                                continue;
                            }
                            let mut clipped = None;
                            let tile = self.atlas.icon_tile(
                                &self.device,
                                icon,
                                bounds,
                                raster,
                                pins,
                                |bounds| {
                                    clipped = clipped_bounds(geometry, bounds);
                                    clipped.is_some()
                                },
                            );
                            emit(geometry, tile, clipped);
                        }
                    }
                }
                DrawCmd::CustomMaterial {
                    bounds,
                    material,
                    uniform_bytes,
                    uniform_len,
                    opacity,
                    vertex_count,
                } => {
                    let registered = self
                        .materials
                        .get(&(material, pass.signature.target))
                        .ok_or(RenderError::MissingMaterial(material))?;
                    revisions.materials.insert((material, registered.revision));
                    if registered.extra_layout.is_some()
                        && registered
                            .extra_group
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .is_none()
                    {
                        return Err(RenderError::MissingMaterialBindGroup(material));
                    }
                    if !registered.shader_clipped && pass.signature.world_space {
                        return Err(RenderError::WorldMaterialRequiresShaderClip(material));
                    }
                    if vertex_count == 0 {
                        continue;
                    }
                    let scissor = if registered.shader_clipped {
                        None
                    } else {
                        if clip.chain != 0 {
                            return Err(RenderError::ShapedMaterialRequiresShaderClip(material));
                        }
                        let Some(scissor) = material_scissor(clip.rect, scale, pass.pixel_extent)
                        else {
                            continue;
                        };
                        Some(scissor)
                    };
                    let len = uniform_len.min(64);
                    let mut bytes = uniform_bytes;
                    bytes[usize::from(len)..].fill(0);
                    let [a, b, c, d] = bytemuck::cast::<_, [[f32; 4]; 4]>(bytes);
                    let params = [a, b, c, d, [f32::from(len), opacity, 0.0, 0.0]];
                    let key = BatchKey {
                        pipeline: Pipeline::Custom(material.0),
                        transform,
                        scissor,
                        vertex_count,
                        barrier: vertex_count != 4 || !registered.batchable,
                    };
                    stats.custom_materials +=
                        u32::from(geometry.push(key, bounds, 0.0, params, clip));
                }
                DrawCmd::PushClip(shape) => {
                    geometry.clips.push(clip);
                    clip = geometry.clip_shape(clip, shape, transform);
                    stats.clip_changes += 1;
                }
                DrawCmd::PopClip => {
                    clip = geometry
                        .clips
                        .pop()
                        .ok_or(RenderError::UnbalancedDrawList)?;
                    stats.clip_changes += 1;
                }
                DrawCmd::PushTransform(local) => {
                    let world = mul(geometry.transforms[transform], local);
                    geometry.transform_stack.push(transform);
                    transform = geometry.transforms.len();
                    geometry.transforms.push(world);
                    raster = glyph_raster(scale, world);
                }
                DrawCmd::PopTransform => {
                    transform = geometry
                        .transform_stack
                        .pop()
                        .ok_or(RenderError::UnbalancedDrawList)?;
                    raster = glyph_raster(scale, geometry.transforms[transform]);
                }
                _ => return Err(RenderError::UnsupportedDrawCommand),
            }
        }
        if !geometry.clips.is_empty() || !geometry.transform_stack.is_empty() {
            return Err(RenderError::UnbalancedDrawList);
        }
        Ok(stats)
    }

    fn texture_flags(
        &self,
        id: TextureId,
        revisions: &mut ResourceRevisions,
    ) -> Result<f32, RenderError> {
        let slot = self
            .textures
            .get(&id)
            .ok_or(RenderError::MissingTexture(id))?;
        revisions.textures.insert((id, slot.revision));
        Ok(slot.flags as f32)
    }

    /// Records a screen overlay or offscreen surface using its prepared logical extent.
    /// Returns [`RenderError::StagingUploadNotSubmitted`] while a staging submission is pending.
    pub fn render_screen(
        &self,
        state: &UiPassState,
        pass: &mut wgpu::RenderPass<'_>,
    ) -> Result<(), RenderError> {
        self.record(state, pass, None)
    }

    /// Records this state inside the caller's active pass with a caller-provided projection.
    /// For world panels pass the camera projection times view matrix.
    /// A prepared state can be drawn with several projections in the same submission.
    /// Returns [`RenderError::StagingUploadNotSubmitted`] while a staging submission is pending.
    /// Custom hardware scissors use a full-sized, orthographic 2D viewport and reset to its extent.
    pub fn render_with_projection(
        &self,
        state: &UiPassState,
        pass: &mut wgpu::RenderPass<'_>,
        projection: Matrix,
    ) -> Result<(), RenderError> {
        self.record(state, pass, Some(projection))
    }

    fn record(
        &self,
        state: &UiPassState,
        pass: &mut wgpu::RenderPass<'_>,
        projection: Option<Matrix>,
    ) -> Result<(), RenderError> {
        if !Arc::ptr_eq(&self.id, &state.renderer_id) {
            return Err(RenderError::ForeignPassState);
        }
        let Some(frame) = &state.prepared else {
            return Ok(());
        };
        if frame.awaiting_staging_submission {
            return Err(RenderError::StagingUploadNotSubmitted);
        }
        let projection = match projection {
            Some(matrix) => matrix,
            None if frame.signature.world_space => return Err(RenderError::ProjectionRequired),
            None => {
                let (width, height) = frame.signature.logical_size;
                ortho_projection(width, height)
            }
        };
        if state.resources.is_empty() {
            return Ok(());
        }
        if state
            .backdrop
            .as_ref()
            .is_some_and(|backdrop| !backdrop.ready)
        {
            return Err(RenderError::BackdropNotPrepared);
        }
        self.record_batches(state, pass, projection, 0..state.resources.len());
        Ok(())
    }

    fn record_batches(
        &self,
        state: &UiPassState,
        pass: &mut wgpu::RenderPass<'_>,
        projection: Matrix,
        batches: std::ops::Range<usize>,
    ) {
        let frame = state.prepared.as_ref().expect("prepared draw batches");
        let view_proj = frame
            .world_from_pixels()
            .map_or(projection, |world| mul(projection, world));
        let target = frame.signature.target;
        let hdr_white_scale = if target.color_format == wgpu::TextureFormat::Rgba16Float {
            state.hdr_white_scale
        } else {
            1.0
        };
        let mut globals = Globals {
            view_proj,
            viewport_size: frame.viewport_size,
            scale_factor: frame.signature.scale,
            target_encoding: if target.color_format.is_srgb() {
                1
            } else if state.target_encoding == ColorTransfer::Srgb {
                2
            } else {
                0
            },
            gamma: self.gamma.gamma,
            contrast: self.gamma.contrast,
            hdr_white_scale,
            padding: 0.0,
            local_transform: IDENTITY,
        };
        let [width, height] = frame.pixel_extent;
        let mut uniforms = state
            .uniforms
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut active_transform = None;
        let mut active_pipeline = None;
        let mut active_scissor = None;
        let pipelines = &self.pipelines[&target];
        if !state.glyph_pins.pages.is_empty() {
            let pins = Arc::clone(&state.glyph_pins);
            pass.on_submitted_work_done(move || drop(pins));
        }
        pass.set_bind_group(1, &state.instances_binding, &[]);
        for (batch, resources) in state.geometry.batcher.batches[batches.clone()]
            .iter()
            .zip(&state.resources[batches])
        {
            let BatchKey {
                pipeline,
                transform,
                scissor,
                vertex_count,
                ..
            } = batch.key;
            if active_scissor != scissor {
                let [x, y, w, h] = scissor.unwrap_or([0, 0, width, height]);
                pass.set_scissor_rect(x, y, w, h);
                active_scissor = scissor;
            }
            if active_transform != Some(transform) {
                globals.local_transform = state.geometry.transforms[transform];
                uniforms.bind(
                    &self.device,
                    &frame.queue,
                    &self.uniform_layout,
                    pass,
                    transform,
                    globals,
                );
                active_transform = Some(transform);
            }
            if active_pipeline != Some(pipeline) {
                match resources {
                    BatchResources::Quad => pass.set_pipeline(&pipelines[0]),
                    BatchResources::Sprite(texture) => {
                        pass.set_pipeline(&pipelines[1]);
                        texture.bind(pass);
                    }
                    BatchResources::Glyph(binding) => {
                        pass.set_pipeline(&pipelines[2]);
                        pass.set_bind_group(2, binding, &[]);
                    }
                    BatchResources::External(texture) => {
                        pass.set_pipeline(&pipelines[3]);
                        texture.bind(pass);
                    }
                    BatchResources::Backdrop(index) => {
                        pass.set_pipeline(&pipelines[3]);
                        let texture =
                            &state.backdrop.as_ref().expect("backdrop state").snapshots[*index];
                        pass.set_bind_group(2, &texture.binding, &[]);
                    }
                    BatchResources::Custom(material) => {
                        pass.set_pipeline(&material.pipeline);
                        let group = material
                            .extra_group
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        if let Some(group) = group.as_ref() {
                            pass.set_bind_group(2, group, &[]);
                        }
                    }
                }
                active_pipeline = Some(pipeline);
            }
            pass.draw(0..vertex_count, batch.start..batch.end);
        }
        if active_scissor.is_some() {
            pass.set_scissor_rect(0, 0, width, height);
        }
    }
}

impl Geometry {
    /// Returns a one-based index within the auxiliary tail until the upload is assembled.
    fn register_auxiliary(&mut self, record: QuadInstance) -> u32 {
        self.auxiliary.push(record);
        self.auxiliary.len() as u32
    }

    /// Attaches a decoration record to the instance just accepted by `push`.
    fn decorate(&mut self, record: QuadInstance) {
        let slot = self.register_auxiliary(record);
        self.instances.last_mut().expect("accepted quad").meta[1] = slot;
    }

    fn append_auxiliary(&mut self) {
        if self.instances.is_empty() || self.auxiliary.is_empty() {
            return;
        }
        let base = self.instances.len() as u32 - 1;
        let rebase = |index: &mut u32| {
            if *index != 0 {
                *index += base;
            }
        };
        for item in &mut self.instances {
            rebase(&mut item.meta[0]);
            rebase(&mut item.meta[1]);
        }
        for record in &mut self.auxiliary {
            rebase(&mut record.meta[0]);
        }
        self.instances.append(&mut self.auxiliary);
    }

    #[inline]
    fn clipped_bounds(&self, local: Bounds, clip: ClipState, transform: usize) -> Option<Bounds> {
        let clip = clip.rect;
        if local.is_empty() {
            return None;
        }
        let mapped = if transform == 0 {
            if clip.min[0] <= local.min[0]
                && clip.min[1] <= local.min[1]
                && local.max[0] <= clip.max[0]
                && local.max[1] <= clip.max[1]
            {
                return Some(local);
            }
            local
        } else {
            transformed_bounds(local, self.transforms[transform]).unwrap_or(clip)
        };
        if clip.is_empty() || mapped.is_empty() {
            return None;
        }
        let visible = mapped.intersection(clip);
        (!visible.is_empty()).then_some(visible)
    }

    #[inline]
    fn push(
        &mut self,
        key: BatchKey,
        bounds: Rect,
        pad: f32,
        params: [[f32; 4]; 5],
        clip: ClipState,
    ) -> bool {
        if bounds.width <= 0.0
            || bounds.height <= 0.0
            || ![bounds.x, bounds.y, bounds.width, bounds.height]
                .into_iter()
                .all(f32::is_finite)
        {
            return false;
        }
        let visual = Bounds {
            min: [bounds.x - pad, bounds.y - pad],
            max: [
                bounds.x + bounds.width + pad,
                bounds.y + bounds.height + pad,
            ],
        };
        let Some(visible) = self.clipped_bounds(visual, clip, key.transform) else {
            return false;
        };
        self.push_visible(key, bounds, params, clip, visible);
        true
    }

    #[inline]
    fn push_visible(
        &mut self,
        key: BatchKey,
        bounds: Rect,
        params: [[f32; 4]; 5],
        clip: ClipState,
        visible: Bounds,
    ) {
        self.batcher.push(key, visible);
        self.instances.push(QuadInstance {
            bounds: bytemuck::cast(bounds),
            clip_rect: clip.rect.as_array(),
            params,
            meta: [clip.chain, 0, 0, 0],
        });
    }
}

fn snap_quad(bounds: Rect, mut border: NineSliceInsets, scale: f32) -> (Rect, NineSliceInsets) {
    let snap = |value: f32| (f64::from(value) * f64::from(scale)).round() / f64::from(scale);
    let (x, y) = (snap(bounds.x), snap(bounds.y));
    let width = snap(bounds.x + bounds.width) - x;
    let height = snap(bounds.y + bounds.height) - y;
    let hairline = |width: f32| {
        if width > 0.0 {
            snap(width).max(f64::from(scale.recip())) as f32
        } else {
            width
        }
    };
    [border.left, border.right, border.top, border.bottom] =
        [border.left, border.right, border.top, border.bottom].map(hairline);
    (
        Rect::new(x as f32, y as f32, width as f32, height as f32),
        border,
    )
}

fn affine_xy(transform: Matrix) -> bool {
    transform[0][3] == 0.0 && transform[1][3] == 0.0 && transform[3][3] == 1.0
}

fn transformed_bounds(bounds: Bounds, transform: Matrix) -> Option<Bounds> {
    if bounds.is_empty() {
        return Some(bounds);
    }
    if !affine_xy(transform) {
        // A projective quad can cross the near plane. Keep a conservative clip and ordering bound.
        return None;
    }
    let [x, y] = bounds.min;
    let [right, bottom] = bounds.max;
    let origin = |axis| transform[3][axis] + transform[0][axis] * x + transform[1][axis] * y;
    let span_x = |axis| transform[0][axis] * (right - x);
    let span_y = |axis| transform[1][axis] * (bottom - y);
    Some(Bounds {
        min: std::array::from_fn(|axis| {
            origin(axis) + span_x(axis).min(0.0) + span_y(axis).min(0.0)
        }),
        max: std::array::from_fn(|axis| {
            origin(axis) + span_x(axis).max(0.0) + span_y(axis).max(0.0)
        }),
    })
}

fn glyph_raster(scale: f32, transform: Matrix) -> GlyphRaster {
    let mut raster = GlyphRaster {
        scale,
        zoom: 1.0,
        offset: [0.0; 2],
    };
    if affine_xy(transform) {
        let [x, y, _, translate] = transform;
        let zoom = x[0].hypot(x[1]).max(y[0].hypot(y[1]));
        if zoom.is_finite() && zoom != 1.0 {
            let octave = zoom.clamp(0.25, f32::from(MAX_GLYPH_Q4)).log2();
            raster.zoom = ((octave * 4.0).round() * 0.25).exp2();
        }
        if x[0] == 1.0 && x[0] == y[1] && x[1] == 0.0 && y[0] == 0.0 {
            raster.offset = [translate[0] * scale, translate[1] * scale];
        }
    }
    raster
}

fn material_scissor(
    clip: Bounds,
    scale: f32,
    [pixel_width, pixel_height]: [u32; 2],
) -> Option<[u32; 4]> {
    if clip.is_empty() {
        return None;
    }
    let [left, top, right, bottom] = clip.as_array();
    let x = ((left * scale).floor() as u32).min(pixel_width);
    let y = ((top * scale).floor() as u32).min(pixel_height);
    let right = ((right * scale).ceil() as u32).min(pixel_width);
    let bottom = ((bottom * scale).ceil() as u32).min(pixel_height);
    (x < right && y < bottom).then(|| [x, y, right - x, bottom - y])
}

fn write_instances(
    target: wgpu::WriteOnly<'_, [u8]>,
    instances: &[QuadInstance],
    permutation: &[u32],
) {
    let (target, _) = target.into_chunks::<{ size_of::<QuadInstance>() }>();
    let drawable = permutation.iter().map(|&index| instances[index as usize]);
    let auxiliary = instances[permutation.len()..].iter().copied();
    target.write_iter(drawable.chain(auxiliary).map(bytemuck::cast));
}

fn mul(a: Matrix, b: Matrix) -> Matrix {
    b.map(|column| {
        std::array::from_fn(|row| {
            a[0][row] * column[0]
                + a[1][row] * column[1]
                + a[2][row] * column[2]
                + a[3][row] * column[3]
        })
    })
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
        assert_eq!(size_of::<Globals>(), 160);
        assert_eq!(std::mem::offset_of!(Globals, local_transform), 96);
    }
}
