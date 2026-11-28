//! Extract → Prepare → Render backend for caller-owned wgpu passes.

use std::{
    mem::size_of,
    num::NonZeroU64,
    sync::{Arc, Mutex},
};

use bytemuck::{Pod, Zeroable};
use fret_render::{DrawCmd, DrawList, MaterialId, Rect, TextureId, UiSurface};
use rustc_hash::FxHashMap;
use thiserror::Error;

use crate::atlas::{FontSource, GlyphAtlas};
use crate::batch::{Batcher, Bounds, Pipeline};

const SIMPLE_PRIMITIVE_FLAG: u32 = 1;
const CACHED_UNIFORMS_PER_TRANSFORM: usize = 4;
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
    /// Min and max corners of the surface-local clip rectangle.
    pub clip_rect: [f32; 4],
    pub params: [[f32; 4]; 5],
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

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
struct Globals {
    view_proj: Matrix,
    viewport_size: [f32; 2],
    scale_factor: f32,
    premultiplied_alpha: u32,
    gamma: [f32; 4],
    local_transform: Matrix,
}

/// Errors emitted by [`WgpuUiRenderer`].
#[derive(Debug, Error)]
pub enum RenderError {
    #[error("draw list contains unbalanced PushClip/PopClip or PushTransform/PopTransform")]
    UnbalancedDrawList,
    #[error("texture {0:?} is not registered")]
    MissingTexture(TextureId),
    #[error("custom material {0:?} is not registered for this surface mode")]
    MissingMaterial(MaterialId),
    #[error("glyph run is outside the draw list glyph buffer")]
    InvalidGlyphRange,
    #[error("font {0} could not be resolved for glyph rasterization")]
    MissingFont(u32),
    #[error("font {0} contains invalid face data")]
    InvalidFont(u32),
    #[error("the glyph atlas cannot fit this frame's glyphs")]
    GlyphAtlasFull,
    #[error("the frame's instance data exceeds the device storage binding limit")]
    InstanceBufferFull,
    #[error("the queue could not stage the instance upload")]
    InstanceUploadFailed,
    #[error("surface size and scale must be finite and positive")]
    InvalidSurface,
}

/// Statistics for the most recently prepared frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub quad_instances: u32,
    pub sprite_instances: u32,
    pub glyph_instances: u32,
    pub external_textures: u32,
    pub custom_materials: u32,
    pub clip_changes: u32,
    pub draw_calls: u32,
}

/// Reusable staging resources owned by the caller.
/// Finish the belt before submitting the encoder and recall it after submission.
#[derive(Debug)]
pub struct InstanceUpload<'a> {
    pub encoder: &'a mut wgpu::CommandEncoder,
    pub belt: &'a mut wgpu::util::StagingBelt,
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
struct UniformSlot {
    buffer: wgpu::Buffer,
    binding: wgpu::BindGroup,
    globals: Globals,
    in_flight: Arc<()>,
}

#[derive(Debug, Default)]
struct Uniforms {
    by_transform: Vec<Vec<UniformSlot>>,
}

#[derive(Debug, Default)]
struct Materials {
    screen: Option<wgpu::RenderPipeline>,
    world: Option<wgpu::RenderPipeline>,
}

/// Hostless renderer with a single grow-only GPU instance buffer.
#[derive(Debug)]
pub struct WgpuUiRenderer {
    device: wgpu::Device,
    queue: Option<wgpu::Queue>,
    target_format: wgpu::TextureFormat,
    surface: UiSurface,
    gamma: GammaParams,
    premultiplied_alpha: bool,
    uniform_layout: wgpu::BindGroupLayout,
    instance_layout: wgpu::BindGroupLayout,
    textures_layout: wgpu::BindGroupLayout,
    uniforms: Mutex<Uniforms>,
    instances_buffer: wgpu::Buffer,
    instances_binding: wgpu::BindGroup,
    sampler: wgpu::Sampler,
    pipelines: [[wgpu::RenderPipeline; 2]; 4],
    textures: FxHashMap<TextureId, wgpu::BindGroup>,
    materials: FxHashMap<MaterialId, Materials>,
    atlas: GlyphAtlas,
    clips: Vec<Bounds>,
    transform_stack: Vec<usize>,
    transforms: Vec<Matrix>,
    batcher: Batcher,
    instances: Vec<QuadInstance>,
    prepared: bool,
    last_stats: FrameStats,
}

impl WgpuUiRenderer {
    /// Initializes a renderer using `Depth32Float` for world-space passes.
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        Self::with_depth_format(device, target_format, wgpu::TextureFormat::Depth32Float)
    }

    /// Initializes a renderer for the caller's color and depth attachment formats.
    pub fn with_depth_format(
        device: &wgpu::Device,
        target_format: wgpu::TextureFormat,
        depth_format: wgpu::TextureFormat,
    ) -> Self {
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
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Fret texture sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let layouts = [
            Some(&uniform_layout),
            Some(&instance_layout),
            Some(&textures_layout),
        ];
        let shaders = [
            ("Fret SDF quad", include_str!("shaders/sdf_quad.wgsl")),
            ("Fret sprite", include_str!("shaders/sprite.wgsl")),
            ("Fret glyph", include_str!("shaders/glyph.wgsl")),
            (
                "Fret external texture",
                include_str!("shaders/external_texture.wgsl"),
            ),
        ];
        let pipelines = std::array::from_fn(|index| {
            let (label, code) = shaders[index];
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{code}").into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &layouts[..if index == 0 { 2 } else { 3 }],
                immediate_size: 0,
            });
            [None, Some(depth_format)]
                .map(|depth| pipeline(device, &layout, &module, label, target_format, depth))
        });
        let (instances_buffer, instances_binding) =
            instance_buffer(device, &instance_layout, size_of::<QuadInstance>() as u64);
        let atlas = GlyphAtlas::new(&textures_layout, &sampler);
        Self {
            device: device.clone(),
            queue: None,
            target_format,
            surface: UiSurface::ScreenOverlay {
                width: 1.0,
                height: 1.0,
                scale_factor: 1.0,
            },
            gamma: GammaParams::default(),
            premultiplied_alpha: false,
            uniform_layout,
            instance_layout,
            textures_layout,
            uniforms: Mutex::default(),
            instances_buffer,
            instances_binding,
            sampler,
            pipelines,
            textures: FxHashMap::default(),
            materials: FxHashMap::default(),
            atlas,
            clips: Vec::new(),
            transform_stack: Vec::new(),
            transforms: Vec::new(),
            batcher: Batcher::default(),
            instances: Vec::new(),
            prepared: false,
            last_stats: FrameStats::default(),
        }
    }

    pub fn target_format(&self) -> wgpu::TextureFormat {
        self.target_format
    }

    pub fn set_gamma(&mut self, gamma: GammaParams) {
        self.gamma = gamma;
    }

    /// Sets whether registered external texture views contain premultiplied color.
    pub fn set_external_premultiplied_alpha(&mut self, premultiplied: bool) {
        self.premultiplied_alpha = premultiplied;
    }

    /// Registers a filterable 2D view for a zero-copy external texture or sprite atlas.
    pub fn register_external_texture(&mut self, id: TextureId, view: wgpu::TextureView) {
        let binding = texture_binding(&self.device, &self.textures_layout, &self.sampler, &view);
        self.textures.insert(id, binding);
    }

    pub fn unregister_external_texture(&mut self, id: TextureId) -> bool {
        let removed = self.textures.remove(&id).is_some();
        self.prepared &= !removed;
        removed
    }

    /// Returns the globals and instance layouts used by custom material pipelines.
    /// Both layouts use binding zero. [`QUAD_SHADER_PRELUDE`] provides the WGSL ABI.
    pub fn material_layouts(&self) -> [&wgpu::BindGroupLayout; 2] {
        [&self.uniform_layout, &self.instance_layout]
    }

    /// Registers a depthless custom material pipeline for 2D surfaces.
    pub fn register_material(&mut self, id: MaterialId, pipeline: wgpu::RenderPipeline) {
        self.materials.entry(id).or_default().screen = Some(pipeline);
    }

    /// Registers a depth-tested custom material pipeline for world-space surfaces.
    pub fn register_world_material(&mut self, id: MaterialId, pipeline: wgpu::RenderPipeline) {
        self.materials.entry(id).or_default().world = Some(pipeline);
    }

    pub fn unregister_material(&mut self, id: MaterialId) -> bool {
        let removed = self.materials.remove(&id).is_some();
        self.prepared &= !removed;
        removed
    }

    /// Clears the previously cached glyph IDs when changing to another font source.
    pub fn clear_glyph_atlas(&mut self) {
        self.atlas.clear();
        self.prepared = false;
    }

    pub fn last_stats(&self) -> FrameStats {
        self.last_stats
    }

    /// Prepares one frame using already cached glyphs, if any.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        draw_list: &DrawList,
        surface: UiSurface,
    ) -> Result<FrameStats, RenderError> {
        self.prepare_with_fonts(device, queue, draw_list, surface, |_| None)
    }

    /// Prepares a frame, querying the caller's font cache on glyph atlas misses.
    /// Use one font ID namespace until [`Self::clear_glyph_atlas`] is called. Submit
    /// the recorded passes before preparing a new frame on this renderer.
    /// Use [`Self::prepare_with_staging`] to reuse instance upload memory.
    pub fn prepare_with_fonts<'a>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        draw_list: &DrawList,
        surface: UiSurface,
        fonts: impl Fn(u32) -> Option<FontSource<'a>>,
    ) -> Result<FrameStats, RenderError> {
        self.prepare_frame(
            device,
            queue,
            draw_list,
            surface,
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

    /// Prepares a frame and records its instance upload into a caller-owned encoder.
    /// Submit the copy before the UI pass. Reuse the staging belt across frames.
    pub fn prepare_with_staging<'a>(
        &mut self,
        queue: &wgpu::Queue,
        draw_list: &DrawList,
        surface: UiSurface,
        fonts: impl Fn(u32) -> Option<FontSource<'a>>,
        upload: InstanceUpload<'_>,
    ) -> Result<FrameStats, RenderError> {
        let device = self.device.clone();
        self.prepare_frame(
            &device,
            queue,
            draw_list,
            surface,
            fonts,
            |buffer, size, instances, permutation| {
                let mut view = upload.belt.write_buffer(upload.encoder, buffer, 0, size);
                write_instances(view.slice(..), instances, permutation);
                Ok(())
            },
        )
    }

    fn prepare_frame<'a>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        draw_list: &DrawList,
        surface: UiSurface,
        fonts: impl Fn(u32) -> Option<FontSource<'a>>,
        upload: impl FnOnce(
            &wgpu::Buffer,
            NonZeroU64,
            &[QuadInstance],
            &[u32],
        ) -> Result<(), RenderError>,
    ) -> Result<FrameStats, RenderError> {
        self.prepared = false;
        self.last_stats = FrameStats::default();
        self.surface = surface;
        let mut stats = match self.collect(device, draw_list, &fonts) {
            Ok(stats) => stats,
            Err(err) => {
                self.batcher.invalidate();
                return Err(err);
            }
        };
        self.batcher.finish();
        stats.draw_calls = self.batcher.batches.len() as u32;
        let size = (self.instances.len() * size_of::<QuadInstance>()) as u64;
        let limits = device.limits();
        let limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        if size > limit {
            return Err(RenderError::InstanceBufferFull);
        }
        if size > self.instances_buffer.size() {
            (self.instances_buffer, self.instances_binding) = instance_buffer(
                device,
                &self.instance_layout,
                size.next_power_of_two().min(limit),
            );
        }
        self.atlas.flush(queue);
        if let Some(size) = NonZeroU64::new(size) {
            upload(
                &self.instances_buffer,
                size,
                &self.instances,
                &self.batcher.permutation,
            )?;
        }
        self.queue = Some(queue.clone());
        self.uniforms
            .get_mut()
            .expect("uniform lock poisoned")
            .by_transform
            .truncate(self.transforms.len());
        self.prepared = true;
        self.last_stats = stats;
        Ok(stats)
    }

    fn collect<'a>(
        &mut self,
        device: &wgpu::Device,
        list: &DrawList,
        fonts: &impl Fn(u32) -> Option<FontSource<'a>>,
    ) -> Result<FrameStats, RenderError> {
        let (width, height) = self.surface.logical_size();
        let scale = self.surface.scale_factor();
        let world = self.is_world();
        let mut stats = FrameStats::default();
        let viewport_size = [width * scale, height * scale];
        if ![width, height, scale, viewport_size[0], viewport_size[1]]
            .iter()
            .all(|v| v.is_finite() && *v > 0.0)
            || matches!(self.surface, UiSurface::WorldSpace3D { pixels_per_unit, .. } if !pixels_per_unit.is_finite() || pixels_per_unit <= 0.0)
        {
            return Err(RenderError::InvalidSurface);
        }
        let pixel_extent = viewport_size.map(|size| size.floor() as u32);
        self.batcher.begin();
        self.instances.clear();
        self.clips.clear();
        let mut clip = Bounds::from_rect(Rect::new(0.0, 0.0, width, height));
        self.transforms.clear();
        self.transforms.push(IDENTITY);
        self.transform_stack.clear();
        let mut transform = 0;
        self.atlas.begin_frame();
        for cmd in &list.commands {
            match *cmd {
                DrawCmd::SdfQuad {
                    bounds,
                    fill,
                    border_color,
                    border_width,
                    corners,
                    shadow_blur,
                } => {
                    let widths = [
                        border_width.left,
                        border_width.right,
                        border_width.top,
                        border_width.bottom,
                    ];
                    let radii = [
                        corners.top_left,
                        corners.top_right,
                        corners.bottom_right,
                        corners.bottom_left,
                    ];
                    let simple = shadow_blur == 0.0
                        && (border_color.a == 0.0 || widths == [0.0; 4])
                        && radii == [0.0; 4];
                    let flags = if simple { SIMPLE_PRIMITIVE_FLAG } else { 0 };
                    let params = [
                        fill.to_array(),
                        border_color.to_array(),
                        radii,
                        widths,
                        [shadow_blur, f32::from_bits(flags), 0.0, 0.0],
                    ];
                    stats.quad_instances += u32::from(self.push(
                        Pipeline::Quad,
                        bounds,
                        shadow_blur.max(0.0) * 3.0,
                        params,
                        clip,
                        transform,
                    ));
                }
                DrawCmd::Sprite {
                    bounds,
                    texture,
                    uv,
                    tint,
                    nine_slice,
                } => {
                    self.require_texture(texture)?;
                    let s = nine_slice.unwrap_or_default();
                    let params = [
                        tint.to_array(),
                        [uv.u0, uv.v0, uv.u1, uv.v1],
                        [s.left, s.right, s.top, s.bottom],
                        [0.0; 4],
                        [0.0; 4],
                    ];
                    stats.sprite_instances += u32::from(self.push(
                        Pipeline::Sprite(texture.0),
                        bounds,
                        0.0,
                        params,
                        clip,
                        transform,
                    ));
                }
                DrawCmd::ExternalTexture {
                    bounds,
                    texture,
                    uv,
                    tint,
                } => {
                    self.require_texture(texture)?;
                    let params = [
                        tint.to_array(),
                        [uv.u0, uv.v0, uv.u1, uv.v1],
                        [0.0; 4],
                        [0.0; 4],
                        [0.0; 4],
                    ];
                    stats.external_textures += u32::from(self.push(
                        Pipeline::External(texture.0),
                        bounds,
                        0.0,
                        params,
                        clip,
                        transform,
                    ));
                }
                DrawCmd::GlyphRun {
                    glyph_start,
                    glyph_count,
                    color,
                } => {
                    let start = glyph_start as usize;
                    let count = glyph_count as usize;
                    let glyphs = list
                        .glyphs
                        .get(start..start.saturating_add(count))
                        .ok_or(RenderError::InvalidGlyphRange)?;
                    if clip.is_empty() {
                        continue;
                    }
                    for &glyph in glyphs {
                        if let Some(tile) = self.atlas.tile(device, glyph, scale, fonts)? {
                            let params = [
                                color.to_array(),
                                tile.uv,
                                [f32::from(u8::from(tile.color)), 0.0, 0.0, 0.0],
                                [0.0; 4],
                                [0.0; 4],
                            ];
                            stats.glyph_instances += u32::from(self.push(
                                Pipeline::Glyph(tile.page),
                                tile.bounds,
                                0.0,
                                params,
                                clip,
                                transform,
                            ));
                        }
                    }
                }
                DrawCmd::CustomMaterial {
                    bounds,
                    material,
                    uniform_bytes,
                    uniform_len,
                } => {
                    if self.material(material, world).is_none() {
                        return Err(RenderError::MissingMaterial(material));
                    }
                    if !world && material_scissor(clip.as_array(), scale, pixel_extent).is_none() {
                        continue;
                    }
                    let mut bytes = uniform_bytes;
                    bytes[usize::from(uniform_len.min(64))..].fill(0);
                    let [a, b, c, d] = bytemuck::cast::<_, [[f32; 4]; 4]>(bytes);
                    let params = [a, b, c, d, [f32::from(uniform_len.min(64)), 0.0, 0.0, 0.0]];
                    stats.custom_materials += u32::from(self.push(
                        Pipeline::Custom(material.0),
                        bounds,
                        0.0,
                        params,
                        clip,
                        transform,
                    ));
                }
                DrawCmd::PushClip(rect) => {
                    self.clips.push(clip);
                    clip = clip.intersection(Bounds::from_rect(rect));
                    stats.clip_changes += 1;
                }
                DrawCmd::PopClip => {
                    clip = self.clips.pop().ok_or(RenderError::UnbalancedDrawList)?;
                    stats.clip_changes += 1;
                }
                DrawCmd::PushTransform(local) => {
                    let parent = self.transforms[transform];
                    self.transform_stack.push(transform);
                    transform = self.transforms.len();
                    self.transforms.push(mul(parent, local));
                }
                DrawCmd::PopTransform => {
                    transform = self
                        .transform_stack
                        .pop()
                        .ok_or(RenderError::UnbalancedDrawList)?;
                }
            }
        }
        if !self.clips.is_empty() || !self.transform_stack.is_empty() {
            return Err(RenderError::UnbalancedDrawList);
        }
        Ok(stats)
    }

    fn require_texture(&self, texture: TextureId) -> Result<(), RenderError> {
        self.textures
            .contains_key(&texture)
            .then_some(())
            .ok_or(RenderError::MissingTexture(texture))
    }

    fn material(&self, id: MaterialId, world: bool) -> Option<&wgpu::RenderPipeline> {
        let material = self.materials.get(&id)?;
        if world {
            material.world.as_ref()
        } else {
            material.screen.as_ref()
        }
    }

    fn is_world(&self) -> bool {
        matches!(self.surface, UiSurface::WorldSpace3D { .. })
    }

    #[inline]
    fn push(
        &mut self,
        pipeline: Pipeline,
        bounds: Rect,
        pad: f32,
        params: [[f32; 4]; 5],
        clip: Bounds,
        transform: usize,
    ) -> bool {
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return false;
        }
        let visual = Bounds {
            min: [bounds.x - pad, bounds.y - pad],
            max: [
                bounds.x + bounds.width + pad,
                bounds.y + bounds.height + pad,
            ],
        };
        let visible = if transform == 0 {
            visual.intersection(clip)
        } else {
            // Projective transforms can cross the near plane. Keep their ordering conservative.
            clip
        };
        if visible.is_empty() {
            return false;
        }
        self.batcher.push(pipeline, visible, transform);
        self.instances.push(QuadInstance {
            bounds: bytemuck::cast(bounds),
            clip_rect: clip.as_array(),
            params,
        });
        true
    }

    /// Records this frame inside the caller's active pass.
    /// Screen and offscreen callers supply [`ortho_projection`]. For a world surface
    /// supply the camera projection times view matrix. Its model origin is the panel center,
    /// with +X to the right and -Y down, matching a centered `WorldUiQuad`.
    /// A prepared draw list may be rendered in successive submissions or with several projections
    /// in one submission. The 2D custom material scissors use the surface's floored physical extent.
    pub fn render<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, mut view_proj: Matrix) {
        let Some(queue) = self
            .queue
            .as_ref()
            .filter(|_| self.prepared && !self.batcher.batches.is_empty())
        else {
            return;
        };
        let (width, height) = self.surface.logical_size();
        let scale = self.surface.scale_factor();
        let viewport_size = [width * scale, height * scale];
        let [pixel_width, pixel_height] = viewport_size.map(|size| size.floor() as u32);
        let world = self.is_world();
        if let UiSurface::WorldSpace3D {
            pixels_per_unit,
            model_matrix,
            ..
        } = self.surface
        {
            let unit = pixels_per_unit.recip();
            let pixels_to_model = [
                [unit, 0.0, 0.0, 0.0],
                [0.0, -unit, 0.0, 0.0],
                [0.0, 0.0, unit, 0.0],
                [-width * unit * 0.5, height * unit * 0.5, 0.0, 1.0],
            ];
            view_proj = mul(view_proj, mul(model_matrix, pixels_to_model));
        }
        let mut uniforms = self.uniforms.lock().expect("uniform lock poisoned");
        let mut active_transform = None;
        let mut last_pipeline = None;
        let mut scissor_changed = false;
        pass.set_bind_group(1, &self.instances_binding, &[]);
        for batch in &self.batcher.batches {
            if !world && matches!(batch.pipeline, Pipeline::Custom(_)) {
                let index = self.batcher.permutation[batch.start as usize] as usize;
                let Some([x, y, width, height]) = material_scissor(
                    self.instances[index].clip_rect,
                    scale,
                    [pixel_width, pixel_height],
                ) else {
                    continue;
                };
                pass.set_scissor_rect(x, y, width, height);
                scissor_changed = true;
            } else if scissor_changed {
                pass.set_scissor_rect(0, 0, pixel_width, pixel_height);
                scissor_changed = false;
            }
            if active_transform != Some(batch.transform) {
                let globals = Globals {
                    view_proj,
                    viewport_size,
                    scale_factor: scale,
                    premultiplied_alpha: u32::from(self.premultiplied_alpha),
                    gamma: [self.gamma.gamma, self.gamma.contrast, 0.0, 0.0],
                    local_transform: self.transforms[batch.transform],
                };
                uniforms.bind(
                    &self.device,
                    queue,
                    &self.uniform_layout,
                    pass,
                    batch.transform,
                    globals,
                );
                active_transform = Some(batch.transform);
            }
            let depth = usize::from(world);
            if last_pipeline != Some(batch.pipeline) {
                match batch.pipeline {
                    Pipeline::Quad => pass.set_pipeline(&self.pipelines[0][depth]),
                    Pipeline::Sprite(id) => {
                        pass.set_pipeline(&self.pipelines[1][depth]);
                        pass.set_bind_group(2, &self.textures[&TextureId(id)], &[]);
                    }
                    Pipeline::Glyph(page) => {
                        pass.set_pipeline(&self.pipelines[2][depth]);
                        pass.set_bind_group(2, self.atlas.binding(page), &[]);
                    }
                    Pipeline::External(id) => {
                        pass.set_pipeline(&self.pipelines[3][depth]);
                        pass.set_bind_group(2, &self.textures[&TextureId(id)], &[]);
                    }
                    Pipeline::Custom(id) => pass.set_pipeline(
                        self.material(MaterialId(id), world)
                            .expect("prepared material"),
                    ),
                }
                last_pipeline = Some(batch.pipeline);
            }
            pass.draw(0..4, batch.start..batch.end);
        }
        if scissor_changed {
            pass.set_scissor_rect(0, 0, pixel_width, pixel_height);
        }
    }
}

fn material_scissor(
    [left, top, right, bottom]: [f32; 4],
    scale: f32,
    [pixel_width, pixel_height]: [u32; 2],
) -> Option<[u32; 4]> {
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
    target.write_iter(permutation.iter().map(|&index| {
        let bytes = bytemuck::bytes_of(&instances[index as usize]);
        *<&[u8; size_of::<QuadInstance>()]>::try_from(bytes).expect("instance stride")
    }));
}

impl Uniforms {
    fn bind(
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

fn buffer_layout(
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

fn instance_buffer(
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

pub(crate) fn texture_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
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

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    label: &str,
    color: wgpu::TextureFormat,
    depth: Option<wgpu::TextureFormat>,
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
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: depth.map(|format| wgpu::DepthStencilState {
            format,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: color,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Bindings and procedural quad helpers for custom WGSL materials.
/// `params[0..4]` holds the payload bytes and `params[4].x` holds its byte length.
pub const QUAD_SHADER_PRELUDE: &str = r"
struct GammaParams {
    gamma: f32,
    contrast: f32,
    padding: vec2<f32>,
}
struct Globals {
    view_proj: mat4x4<f32>,
    viewport_size: vec2<f32>,
    scale_factor: f32,
    premultiplied_alpha: u32,
    gamma: GammaParams,
    local_transform: mat4x4<f32>,
}
struct QuadInstance {
    bounds: vec4<f32>,
    clip_rect: vec4<f32>,
    params: array<vec4<f32>, 5>,
}
struct QuadVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(1) unit: vec2<f32>,
    @location(2) surface_position: vec3<f32>,
    @location(3) @interpolate(flat) instance: u32,
}
@group(0) @binding(0) var<uniform> globals: Globals;
@group(1) @binding(0) var<storage, read> instances: array<QuadInstance>;

fn quad_vertex(vertex: u32, instance: u32, padding: f32) -> QuadVertex {
    let bounds = instances[instance].bounds;
    let unit = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
    let point = bounds.xy - padding + unit * (bounds.zw + 2.0 * padding);
    let surface = globals.local_transform * vec4<f32>(point, 0.0, 1.0);
    return QuadVertex(globals.view_proj * surface, point, unit, surface.xyw, instance);
}

fn outside_clip(in_vertex: QuadVertex, rect: vec4<f32>) -> bool {
    let point = in_vertex.surface_position.xy / in_vertex.surface_position.z;
    return any(point < rect.xy) || any(point >= rect.zw);
}

fn premultiply(color: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(color.rgb * color.a, color.a);
}
";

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
        assert_eq!(size_of::<QuadInstance>(), 112);
        assert_eq!(std::mem::offset_of!(QuadInstance, params), 32);
        assert_eq!(size_of::<Globals>(), 160);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod pixel_tests {
    use super::*;
    use fret_render::{Color, Corners, GlyphKey, NineSliceInsets, PositionedGlyph, UvRect};

    const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
    const SIDE: u32 = 128;

    fn texture(
        device: &wgpu::Device,
        width: u32,
        height: u32,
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

    fn put(queue: &wgpu::Queue, texture: &wgpu::Texture, bytes: &[u8]) {
        queue.write_texture(
            texture.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(texture.width() * 4),
                rows_per_image: None,
            },
            texture.size(),
        );
    }

    fn render_pixels(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &WgpuUiRenderer,
        projections: impl IntoIterator<Item = Matrix>,
        depth: Option<f32>,
    ) -> Vec<[u8; 4]> {
        let target = texture(
            device,
            SIDE,
            SIDE,
            FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let view = target.create_view(&Default::default());
        let depth_view = depth.map(|_| {
            texture(
                device,
                SIDE,
                SIDE,
                wgpu::TextureFormat::Depth32Float,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            )
            .create_view(&Default::default())
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(SIDE * SIDE * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: depth.zip(depth_view.as_ref()).map(|(value, view)| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(value),
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }
                }),
                ..Default::default()
            });
            for projection in projections {
                renderer.render(&mut pass, projection);
            }
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(SIDE * 4),
                    rows_per_image: None,
                },
            },
            target.size(),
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
        bytemuck::cast_slice(&readback.get_mapped_range(..).unwrap()).to_vec()
    }

    fn at(pixels: &[[u8; 4]], x: u32, y: u32) -> [u8; 4] {
        pixels[(x + y * SIDE) as usize]
    }

    fn quad(bounds: Rect, fill: Color) -> DrawCmd {
        DrawCmd::SdfQuad {
            bounds,
            fill,
            border_color: Color::TRANSPARENT,
            border_width: NineSliceInsets::all(0.0),
            corners: Corners::default(),
            shadow_blur: 0.0,
        }
    }

    fn headless_gpu() -> (wgpu::Device, wgpu::Queue) {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
            .expect("headless GPU adapter");
        pollster::block_on(adapter.request_device(&Default::default()))
            .expect("headless GPU device")
    }

    fn register_solid_material(device: &wgpu::Device, renderer: &mut WgpuUiRenderer) {
        let layouts = renderer.material_layouts().map(Some);
        let material_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &layouts,
            immediate_size: 0,
        });
        let material_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}{}", r"
                @vertex fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
                    return quad_vertex(vertex, instance, 0.0);
                }
                @fragment fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
                    return premultiply(instances[input.instance].params[0]);
                }"
            ).into()),
        });
        renderer.register_material(
            MaterialId(1),
            pipeline(
                device,
                &material_layout,
                &material_shader,
                "test material",
                FORMAT,
                None,
            ),
        );
    }

    fn solid_material(bounds: Rect, color: Color) -> DrawCmd {
        let mut bytes = [0u8; 64];
        bytes[..16].copy_from_slice(bytemuck::bytes_of(&color));
        DrawCmd::CustomMaterial {
            bounds,
            material: MaterialId(1),
            uniform_bytes: bytes,
            uniform_len: 16,
        }
    }

    #[test]
    fn fractional_dpi_scissor_stays_within_the_attachment_and_skips_empty_draws() {
        let (device, queue) = headless_gpu();
        let mut renderer = WgpuUiRenderer::new(&device, FORMAT);
        register_solid_material(&device, &mut renderer);
        let logical = 103.0;
        let surface = UiSurface::Offscreen {
            width: logical,
            height: logical,
            scale_factor: 1.25,
        };
        let full = Rect::new(0.0, 0.0, logical, logical);
        let mut list = DrawList::new();
        list.push(DrawCmd::PushClip(Rect::new(84.0, 84.0, 19.0, 19.0)));
        list.push(solid_material(full, Color::from_linear(0.0, 1.0, 0.0, 1.0)));
        list.push(DrawCmd::PopClip);
        list.push(quad(Rect::new(8.0, 8.0, 16.0, 16.0), Color::WHITE));
        list.push(DrawCmd::PushClip(Rect::new(102.5, 0.0, 0.5, logical)));
        list.push(solid_material(full, Color::WHITE));
        list.push(DrawCmd::PopClip);

        let stats = renderer.prepare(&device, &queue, &list, surface).unwrap();
        let matrices = [ortho_projection(logical, logical)];
        let pixels = render_pixels(&device, &queue, &renderer, matrices, None);
        assert_eq!(at(&pixels, SIDE - 1, SIDE - 1), [0, 255, 0, 255]);
        assert_eq!(at(&pixels, SIDE - 1, 16), [0; 4]);
        assert_eq!(at(&pixels, 16, 16), [255; 4]);
        assert_eq!(stats.custom_materials, 1);
        assert_eq!(stats.draw_calls, 2);
    }

    #[test]
    fn retained_frame_recycles_uniforms_and_keeps_each_projection_in_one_submit() {
        let (device, queue) = headless_gpu();
        let mut renderer = WgpuUiRenderer::new(&device, FORMAT);
        let side = SIDE as f32;
        let surface = UiSurface::Offscreen {
            width: side,
            height: side,
            scale_factor: 1.0,
        };
        let mut list = DrawList::new();
        list.push(quad(Rect::new(8.0, 8.0, 8.0, 8.0), Color::WHITE));
        renderer.prepare(&device, &queue, &list, surface).unwrap();
        let translated = |x: u32| {
            let mut matrix = ortho_projection(side, side);
            matrix[3][0] += 2.0 * x as f32 / side;
            matrix
        };

        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            [translated(0), translated(32)],
            None,
        );
        assert_eq!(at(&pixels, 12, 12), [255; 4]);
        assert_eq!(at(&pixels, 44, 12), [255; 4]);
        for offset in [0, 4, 8, 12] {
            let pixels = render_pixels(&device, &queue, &renderer, [translated(offset)], None);
            assert_eq!(at(&pixels, 12 + offset, 12), [255; 4]);
            assert_eq!(at(&pixels, 44, 12), [0; 4]);
        }
        assert_eq!(renderer.uniforms.lock().unwrap().by_transform[0].len(), 2);

        let offsets = [0, 16, 32, 48, 64, 80];
        let pixels = render_pixels(&device, &queue, &renderer, offsets.map(translated), None);
        for offset in offsets {
            assert_eq!(at(&pixels, 12 + offset, 12), [255; 4]);
        }
        assert_eq!(
            renderer.uniforms.lock().unwrap().by_transform[0].len(),
            CACHED_UNIFORMS_PER_TRANSFORM
        );
    }

    #[test]
    fn offscreen_primitives_sample_clip_and_blend_with_perspective_depth() {
        let (device, queue) = headless_gpu();
        let mut renderer = WgpuUiRenderer::new(&device, FORMAT);
        renderer.set_gamma(GammaParams {
            gamma: 1.8,
            contrast: 0.1,
        });
        let surface = UiSurface::Offscreen {
            width: SIDE as f32,
            height: SIDE as f32,
            scale_factor: 1.0,
        };
        let projection = ortho_projection(SIDE as f32, SIDE as f32);
        let red = Color::from_linear(1.0, 0.0, 0.0, 1.0);
        let green = Color::from_linear(0.0, 1.0, 0.0, 1.0);
        let blue = Color::from_linear(0.0, 0.0, 1.0, 1.0);
        let usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
        let sprite = texture(&device, 6, 6, FORMAT, usage);
        let sprite_bytes: [[u8; 4]; 36] = std::array::from_fn(|i| match (i % 6, i / 6) {
            (0..=1, _) => [255, 0, 0, 255],
            (4..=5, _) => [0, 0, 255, 255],
            (_, 0..=1) => [255, 255, 0, 255],
            (_, 4..=5) => [0, 255, 255, 255],
            _ => [0, 255, 0, 255],
        });
        put(&queue, &sprite, bytemuck::cast_slice(&sprite_bytes));
        renderer.register_external_texture(TextureId(1), sprite.create_view(&Default::default()));
        let external = texture(&device, 1, 1, FORMAT, usage);
        put(&queue, &external, &[255, 0, 255, 255]);
        renderer.register_external_texture(TextureId(2), external.create_view(&Default::default()));
        register_solid_material(&device, &mut renderer);

        let mut list = DrawList::default();
        list.push(DrawCmd::SdfQuad {
            bounds: Rect::new(8.0, 8.0, 24.0, 24.0),
            fill: red,
            border_color: green,
            border_width: NineSliceInsets {
                left: 3.0,
                right: 1.0,
                top: 2.0,
                bottom: 4.0,
            },
            corners: Corners::all(6.0),
            shadow_blur: 3.0,
        });
        list.push(DrawCmd::SdfQuad {
            bounds: Rect::new(44.0, 8.0, 24.0, 24.0),
            fill: Color::WHITE,
            border_color: Color::TRANSPARENT,
            border_width: NineSliceInsets::default(),
            corners: Corners::all(4.0),
            shadow_blur: -3.0,
        });
        list.push(DrawCmd::SdfQuad {
            bounds: Rect::new(84.0, 8.0, 24.0, 24.0),
            fill: Color::TRANSPARENT,
            border_color: Color::TRANSPARENT,
            border_width: NineSliceInsets::default(),
            corners: Corners::all(4.0),
            shadow_blur: 3.0,
        });
        list.push(DrawCmd::Sprite {
            bounds: Rect::new(8.0, 44.0, 32.0, 24.0),
            texture: TextureId(1),
            uv: UvRect::FULL,
            tint: Color::WHITE,
            nine_slice: Some(NineSliceInsets::all(2.0)),
        });
        list.push(DrawCmd::PushClip(Rect::new(52.0, 46.0, 18.0, 18.0)));
        list.push(DrawCmd::PushClip(Rect::new(55.0, 50.0, 20.0, 10.0)));
        list.push(DrawCmd::ExternalTexture {
            bounds: Rect::new(48.0, 44.0, 26.0, 24.0),
            texture: TextureId(2),
            uv: UvRect::FULL,
            tint: Color::WHITE,
        });
        list.push(DrawCmd::PopClip);
        list.push(DrawCmd::PopClip);
        list.push(DrawCmd::PushClip(Rect::new(87.0, 44.0, 8.0, 10.0)));
        list.push(solid_material(Rect::new(82.0, 44.0, 20.0, 24.0), green));
        list.push(DrawCmd::PopClip);
        let ahem = swash::FontRef::from_index(font_test_data::AHEM, 0).unwrap();
        list.push_glyph_run(
            &[PositionedGlyph {
                key: GlyphKey {
                    font_id: 0,
                    glyph_id: ahem.charmap().map('A'),
                    size_px_q4: 256,
                },
                x: 8.0,
                y: 100.0,
            }],
            blue,
        );
        list.push_glyph_run(
            &[PositionedGlyph {
                key: GlyphKey {
                    font_id: 1,
                    glyph_id: 2,
                    size_px_q4: 256,
                },
                x: 40.0,
                y: 100.0,
            }],
            Color::WHITE,
        );
        let noto = swash::FontRef::from_index(ttf_noto_sans::REGULAR, 0).unwrap();
        list.push_glyph_run(
            &[PositionedGlyph {
                key: GlyphKey {
                    font_id: 2,
                    glyph_id: noto.charmap().map('O'),
                    size_px_q4: 384,
                },
                x: 68.0,
                y: 100.0,
            }],
            Color::WHITE,
        );
        let mut shift = IDENTITY;
        shift[3][0] = -10.0;
        list.push(DrawCmd::PushTransform(shift));
        list.push(quad(Rect::new(110.0, 82.0, 12.0, 12.0), red));
        list.push(DrawCmd::PopTransform);
        let stats = renderer
            .prepare_with_fonts(&device, &queue, &list, surface, |id| {
                [
                    font_test_data::AHEM,
                    font_test_data::CBDT,
                    ttf_noto_sans::REGULAR,
                ]
                .get(id as usize)
                .map(|&data| FontSource {
                    data,
                    index: 0,
                    normalized_coords: &[],
                    embolden: false,
                    skew_degrees: None,
                })
            })
            .unwrap();
        assert_eq!(stats.glyph_instances, 3);
        assert_eq!(stats.sprite_instances, 1);
        let pixels = render_pixels(&device, &queue, &renderer, [projection], None);
        assert_eq!(at(&pixels, 20, 20), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, 9, 20), [0, 255, 0, 255]);
        assert_eq!(at(&pixels, 30, 20), [255, 0, 0, 255]);
        assert!(at(&pixels, 8, 8)[1] < 20, "rounded corner");
        assert!(
            (1..100).contains(&at(&pixels, 6, 20)[3]),
            "drop shadow outside rect"
        );
        assert!(
            at(&pixels, 44, 20)[0] < at(&pixels, 56, 20)[0],
            "inset edge is darker"
        );
        assert!(
            (120..=129).contains(&at(&pixels, 96, 20)[3]),
            "shadow under a transparent fill"
        );
        assert_eq!(at(&pixels, 8, 53), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, 20, 53), [0, 255, 0, 255]);
        assert_eq!(at(&pixels, 39, 53), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, 20, 44), [255, 255, 0, 255]);
        assert_eq!(at(&pixels, 56, 53), [255, 0, 255, 255]);
        assert_eq!(at(&pixels, 71, 53), [0; 4]);
        assert_eq!(at(&pixels, 54, 53), [0; 4]);
        assert_eq!(at(&pixels, 88, 48), [0, 255, 0, 255]);
        assert_eq!(at(&pixels, 86, 48), [0; 4]);
        assert_eq!(at(&pixels, 15, 94), [0, 0, 255, 255]);
        assert!(
            (85..102).any(|y| (40..60).any(|x| {
                let [red, green, blue, alpha] = at(&pixels, x, y);
                alpha > 0 && (red != green || green != blue)
            })),
            "RGBA glyph retains its color"
        );
        assert!((82..101).any(|y| (68..88).any(|x| at(&pixels, x, y)[3] > 200)));
        assert_eq!(
            at(&pixels, 78, 91),
            [0; 4],
            "zero mask coverage in the glyph interior"
        );
        assert_eq!(at(&pixels, 104, 87), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, 114, 87), [0; 4]);

        put(&queue, &external, &[0, 255, 255, 255]);
        renderer.prepare(&device, &queue, &list, surface).unwrap();
        let pixels = render_pixels(&device, &queue, &renderer, [projection], None);
        assert_eq!(at(&pixels, 56, 53), [0, 255, 255, 255]);

        list.clear();
        list.push(quad(Rect::new(0.0, 0.0, 64.0, 64.0), red));
        let mut away = IDENTITY;
        away[3][2] = -16.0;
        list.push(DrawCmd::PushTransform(away));
        list.push(quad(Rect::new(0.0, 0.0, 64.0, 64.0), blue));
        list.push(DrawCmd::PopTransform);
        let world = UiSurface::WorldSpace3D {
            width: 64.0,
            height: 64.0,
            pixels_per_unit: 32.0,
            model_matrix: glam::Mat4::from_translation(glam::vec3(0.0, 0.0, -3.0))
                .to_cols_array_2d(),
        };
        renderer.prepare(&device, &queue, &list, world).unwrap();
        let perspective =
            glam::Mat4::perspective_rh(60_f32.to_radians(), 1.0, 0.1, 10.0).to_cols_array_2d();
        let pixels = render_pixels(&device, &queue, &renderer, [perspective], Some(1.0));
        assert_eq!(
            at(&pixels, 64, 64),
            [0, 0, 255, 255],
            "near UI never writes depth"
        );
        assert_eq!(
            at(&pixels, 28, 64),
            [255, 0, 0, 255],
            "near quad is wider in perspective"
        );
        assert_eq!(at(&pixels, 5, 64), [0; 4]);
        let pixels = render_pixels(&device, &queue, &renderer, [perspective], Some(0.5));
        assert_eq!(
            at(&pixels, 64, 64),
            [0; 4],
            "existing scene depth occludes the world panel"
        );
    }
}
