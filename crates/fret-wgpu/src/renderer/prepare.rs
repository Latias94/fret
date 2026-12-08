//! Prepare signatures, uploads, and pipeline resource resolution.

use std::{
    cell::Cell,
    num::NonZeroU64,
    sync::{Arc, PoisonError},
};

use super::resources::FrameBuffers;
use crate::batch::BatchBreak;
use fret_render::{
    BlendMode, DrawList, FontResolver, MaterialId, TextureId, UiSurface, font_resolver,
};

use super::{
    BatchResources, FrameStats, Geometry, PassTargetKey, Pipeline, PrepareSignature, PreparedPass,
    RenderError, ResourceRevisions, UiPassState, WgpuUiRenderer,
};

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

impl WgpuUiRenderer {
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
            |buffers, size, geometry, clips| {
                let mut upload = queue
                    .write_buffer_with(&buffers.instances, 0, size)
                    .ok_or(RenderError::InstanceUploadFailed)?;
                write_instances(upload.slice(..), geometry);
                if !clips.is_empty() {
                    queue.write_buffer(&buffers.clips, 0, clips);
                }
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
        let stats = self.prepare_frame(
            state,
            upload.queue,
            draw_list,
            (target, surface),
            fonts,
            |buffers, size, geometry, clips| {
                {
                    let mut view =
                        upload
                            .belt
                            .write_buffer(upload.encoder, &buffers.instances, 0, size);
                    write_instances(view.slice(..), geometry);
                }
                if let Some(size) = NonZeroU64::new(clips.len() as u64) {
                    let mut view =
                        upload
                            .belt
                            .write_buffer(upload.encoder, &buffers.clips, 0, size);
                    view.slice(..).copy_from_slice(clips);
                }
                Ok(())
            },
        )?;
        if let Some(frame) = &mut state.prepared {
            frame.awaiting_staging_submission = stats.instance_upload_bytes != 0;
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
        upload: impl FnOnce(&FrameBuffers, NonZeroU64, &Geometry, &[u8]) -> Result<(), RenderError>,
    ) -> Result<FrameStats, RenderError> {
        if !Arc::ptr_eq(&state.renderer_id, &self.id) {
            return Err(RenderError::ForeignPassState);
        }
        self.atlas.collect_retired_pages();
        if let Some(atlas) = self.private_atlas.as_mut() {
            atlas.collect_retired_pages();
        }
        let signature = PrepareSignature {
            draw_list: list.cache_key(),
            logical_size: surface.logical_size(),
            scale: surface.scale_factor(),
            world_space: matches!(surface, UiSurface::WorldSpace3D { .. }),
            admission: self.admission_limits,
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
            state.revisions.textures.clear();
            state.pipeline_pins = [None, None];
            state.glyph_pins.retire();
            state.glyph_pins = Arc::default();
            return Err(RenderError::InvalidSurface);
        }
        if let Some(frame) = state.prepared.as_mut().filter(|frame| {
            !frame.awaiting_staging_submission
                && !frame.unresolved_font
                && frame.queue == *queue
                && frame.signature == signature
                && (!frame.consulted_atlas || frame.atlas_revision == atlas_revision)
                && self.resources_current(&state.revisions)
        }) {
            frame.surface = surface;
            if self.refresh_texture_bindings(&mut state.revisions) {
                if let Some(layers) = &mut state.layers {
                    layers.ready = false;
                }
                if let Some(backdrop) = &mut state.backdrop {
                    backdrop.invalidate();
                }
            }
            state.last_stats.instance_upload_bytes = 0;
            state.last_stats.atlas_rasterizations = 0;
            state.last_stats.atlas_upload_bytes = 0;
            state.frame_buffers.observe_reuse();
            state.observe_retained_capacity(&self.device);
            return Ok(state.last_stats);
        }
        let mut pass = PreparedPass {
            queue: queue.clone(),
            signature,
            surface,
            atlas_revision,
            consulted_atlas: false,
            awaiting_staging_submission: false,
            unresolved_font: false,
            viewport_size,
            pixel_extent: viewport_size.map(|size| size.ceil() as u32),
            max_texture_dimension: self
                .device
                .limits()
                .max_texture_dimension_2d
                .min(signature.admission.max_attachment_dimension),
        };
        let admitted = self.preflight_compositing(state, list, &mut pass)?;
        state.prepared = None;
        state.last_stats = FrameStats::default();
        state.resources.clear();
        state.pipeline_pins = [None, None];
        if admitted.is_none() {
            state.revisions.textures.clear();
            state.revisions.materials.clear();
        }
        if !self.pipelines.contains_key(&target)
            && let Err(error) = self.validate_target(target)
        {
            state.glyph_pins.retire();
            state.glyph_pins = Arc::default();
            return Err(error);
        }
        self.atlas.begin_frame();
        if let Some(atlas) = self.private_atlas.as_mut() {
            atlas.begin_frame();
        }
        // Recorded passes keep the old pin set until their GPU work completes.
        if Arc::get_mut(&mut state.glyph_pins).is_none() {
            state.glyph_pins.retire();
            state.glyph_pins = Arc::default();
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
        let mut stats = if let Some(stats) = admitted {
            stats
        } else {
            self.collect(
                geometry,
                list,
                (&mut pass, state.layers.as_deref()),
                &mut state.revisions,
                &resolve,
                Some(pins),
            )
            .inspect_err(|_| {
                geometry.batcher.invalidate();
                pins.clear();
            })?
        };
        if !self.capabilities.backdrop && !geometry.backdrops.is_empty() {
            geometry.batcher.invalidate();
            pins.clear();
            return Err(RenderError::UnsupportedBackdropTarget);
        }
        let layer_target = if geometry.layers.active_count > 0 {
            let Some(target) = self.isolated_layer_target() else {
                geometry.batcher.invalidate();
                pins.clear();
                return Err(RenderError::UnsupportedLayerTarget);
            };
            Some(target)
        } else {
            None
        };
        geometry.batcher.finish();
        stats.draw_calls = geometry.batcher.batches.len() as u32;
        stats.batch_breaks = geometry.batcher.breaks;
        let size = geometry.instances.pack(&geometry.batcher.batches);
        let clips = bytemuck::cast_slice(&geometry.gpu_clips);
        let limits = self.device.limits();
        let limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        if size > limit || clips.len() as u64 > limit {
            pins.clear();
            return Err(RenderError::InstanceBufferFull);
        }
        let storage_grew = state
            .frame_buffers
            .grow(&self.device, size, clips.len() as u64, limit);
        state
            .uniforms
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .update_geometry(&geometry.transforms, storage_grew);
        if let Some(size) = NonZeroU64::new(size) {
            upload(&state.frame_buffers, size, geometry, clips).inspect_err(|_| pins.clear())?;
        }
        pass.unresolved_font = unresolved_font.get();
        stats.instance_upload_bytes = size + clips.len() as u64;
        stats.atlas_rasterizations = self.atlas.rasterizations;
        stats.atlas_upload_bytes = self.atlas.flush(queue);
        if let Some(atlas) = self.private_atlas.as_mut() {
            atlas.flush(queue);
        }
        self.pipelines
            .entry(target)
            .or_insert_with(|| self.shaders.pipelines(&self.device, target));
        if let Some(target) = layer_target {
            self.pipelines
                .entry(target)
                .or_insert_with(|| self.shaders.pipelines(&self.device, target));
        }
        let mut backdrop_ct = 0;
        let mut captures_in_layer = false;
        let mut scene_layers = [false; 2];
        let mut scene_masks = [false; 2];
        let mut filtered_scene_coverage = false;
        for (index, batch) in geometry.batcher.batches.iter().enumerate() {
            let batch_target = if let Some(scope) = batch.key.scope.checked_sub(1) {
                if geometry.layers.draws[scope as usize].pixels.is_none() {
                    stats.draw_calls -= 1;
                    state.resources.push(BatchResources::Inactive);
                    continue;
                }
                layer_target.expect("active layer target")
            } else {
                target
            };
            let resources = match batch.key.pipeline {
                Pipeline::SimpleQuad | Pipeline::Quad => BatchResources::Quad,
                Pipeline::Glyph(page) => BatchResources::Glyph(self.atlas.binding(page).clone()),
                Pipeline::PrivateGlyph(page) => BatchResources::Glyph(
                    self.private_atlas
                        .as_ref()
                        .expect("prepared private glyph atlas")
                        .binding(page)
                        .clone(),
                ),
                Pipeline::Sprite(id) | Pipeline::External(id) => {
                    let id = TextureId(id);
                    state
                        .revisions
                        .textures
                        .get_mut(&id)
                        .expect("collected texture revision")
                        .binding
                        .get_or_insert_with(|| Arc::clone(&self.textures[&id]));
                    if matches!(batch.key.pipeline, Pipeline::Sprite(_)) {
                        BatchResources::Sprite(id)
                    } else {
                        BatchResources::External(id)
                    }
                }
                Pipeline::Backdrop(id) => {
                    backdrop_ct += 1;
                    captures_in_layer |= batch.key.scope != 0;
                    stats.draw_calls += u32::from(batch_target.sample_count() > 1);
                    BatchResources::Backdrop(id as usize)
                }
                Pipeline::Layer(id) => {
                    let layer = geometry
                        .layers
                        .bind_batches(id, index, &geometry.batcher.batches);
                    let pixels = layer.pixels;
                    let uses_parent_scene = layer.uses_parent_scene();
                    let mode = layer.blend_mode;
                    let parent = layer.parent;
                    let filtered = layer.is_filtered();
                    if pixels.is_none() {
                        stats.draw_calls -= 1;
                    } else if uses_parent_scene {
                        scene_layers[usize::from(filtered)] = true;
                        filtered_scene_coverage |= filtered
                            && parent.checked_sub(1).is_some_and(|parent| {
                                geometry.layers.draws[parent as usize].uses_parent_scene()
                            });
                        stats.draw_calls += 1;
                    } else if mode != BlendMode::SrcOver || filtered {
                        self.ensure_layer_blend(batch_target, mode, filtered);
                        let parent_uses_scene = parent.checked_sub(1).is_some_and(|parent| {
                            geometry.layers.draws[parent as usize].uses_parent_scene()
                        });
                        let scene_mask = parent_uses_scene && mode == BlendMode::DstIn;
                        if scene_mask {
                            scene_masks[usize::from(filtered)] = true;
                        } else if parent_uses_scene && filtered && mode != BlendMode::SrcOver {
                            self.ensure_layer_blend(batch_target, BlendMode::SrcOver, true);
                        }
                        stats.draw_calls += u32::from(
                            matches!(mode, BlendMode::Screen | BlendMode::Multiply) || scene_mask,
                        );
                    }
                    BatchResources::Layer(id as usize)
                }
                Pipeline::Custom(id) => {
                    let id = MaterialId(id);
                    let material = Arc::clone(&self.materials[&(id, batch_target)]);
                    BatchResources::Custom(material)
                }
                Pipeline::RenderSlot(index) => {
                    stats.draw_calls -= 1;
                    BatchResources::RenderSlot(index as usize)
                }
            };
            state.resources.push(resources);
        }
        if backdrop_ct == 0 {
            state.backdrop = None;
        } else {
            self.ensure_backdrop_pipelines(
                target,
                captures_in_layer,
                scene_layers,
                scene_masks,
                filtered_scene_coverage,
            );
            let backdrop = state.backdrop.get_or_insert_with(Box::default);
            backdrop.resize(geometry.backdrops.len(), backdrop_ct);
            backdrop
                .prepare_prefix(self, geometry, &mut state.revisions, target)
                .inspect_err(|_| {
                    pins.clear();
                    state.resources.clear();
                    state.revisions.textures.clear();
                    state.backdrop = None;
                })?;
        }
        if geometry.layers.active_count == 0 {
            state.layers = None;
        } else {
            let layers = state.layers.get_or_insert_with(Box::default);
            layers.resize(geometry.layers.count());
            layers.retire_replaced(&geometry.layers.draws);
        }
        state.pipeline_pins = [Some(target), layer_target]
            .map(|key| key.map(|key| Arc::clone(self.pipeline_owners.entry(key).or_default())));
        state.prepared = Some(pass);
        state.last_stats = stats;
        state.observe_retained_capacity(&self.device);
        Ok(stats)
    }

    fn preflight_compositing(
        &mut self,
        state: &mut UiPassState,
        list: &DrawList,
        pass: &mut PreparedPass,
    ) -> Result<Option<FrameStats>, RenderError> {
        if !super::admission::needs_compositing_preflight(
            list,
            pass,
            state.layers.as_deref(),
            state.backdrop.is_some(),
        ) {
            return Ok(None);
        }
        let mut geometry = std::mem::take(&mut self.admission_geometry);
        let mut revisions = std::mem::take(&mut self.admission_revisions);
        revisions.textures.clear();
        revisions.materials.clear();
        let checked = self
            .collect(
                &mut geometry,
                list,
                (pass, state.layers.as_deref()),
                &mut revisions,
                &|_| None,
                None,
            )
            .and_then(|stats| {
                super::admission::admit_attachments(&geometry, pass, state.backdrop.as_deref())?;
                Ok(stats)
            });
        let result = match checked {
            Ok(stats) if list.glyphs().is_empty() && list.icons().is_empty() => {
                std::mem::swap(&mut geometry, &mut state.geometry);
                std::mem::swap(&mut revisions, &mut state.revisions);
                Ok(Some(stats))
            }
            Ok(_) => {
                geometry.batcher.invalidate();
                Ok(None)
            }
            Err(
                error @ (RenderError::GpuAdmissionExceeded { .. }
                | RenderError::GpuAdmissionOverflow),
            ) => {
                geometry.batcher.invalidate();
                Err(error)
            }
            Err(_) => {
                // Let the normal collection path preserve its error ordering and invalidation.
                geometry.batcher.invalidate();
                Ok(None)
            }
        };
        revisions.textures.clear();
        self.admission_geometry = geometry;
        self.admission_revisions = revisions;
        result
    }

    fn resources_current(&self, revisions: &ResourceRevisions) -> bool {
        revisions.textures.iter().all(|(id, prepared)| {
            self.textures
                .get(id)
                .is_some_and(|slot| slot.geometry_revision == prepared.geometry_revision)
        }) && revisions.materials.iter().all(|(id, target, revision)| {
            self.materials
                .get(&(*id, *target))
                .is_some_and(|material| material.revision == *revision)
        })
    }

    fn refresh_texture_bindings(&self, revisions: &mut ResourceRevisions) -> bool {
        let mut changed = false;
        for (id, prepared) in &mut revisions.textures {
            if let Some(binding) = &mut prepared.binding {
                let current = &self.textures[id];
                let content_revision = current.content_revision();
                if prepared.content_revision != content_revision {
                    prepared.content_revision = content_revision;
                    changed = true;
                }
                if !Arc::ptr_eq(current, binding) {
                    *binding = Arc::clone(current);
                    changed = true;
                }
            }
        }
        changed
    }
}

fn write_instances(target: wgpu::WriteOnly<'_, [u8]>, geometry: &Geometry) {
    geometry.instances.write(
        target,
        &geometry.batcher.batches,
        &geometry.batcher.permutation,
    );
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn clipped_layer_with_an_icon_collects_once_when_admission_fits() {
    use fret_render::{ClipShape, Color, Corners, Icon, IconPath, IconStyle, Rect};

    let (adapter, device, queue) = super::noop_device();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let format = wgpu::TextureFormat::Rgba16Float;
    let target = PassTargetKey::new(format);
    renderer.capabilities.isolated_layer_format = Some(format);
    renderer
        .pipelines
        .insert(target, renderer.shaders.pipelines(&device, target));
    let mut state = renderer.create_pass_state();
    let surface = UiSurface::Offscreen {
        width: 128.0,
        height: 128.0,
        scale_factor: 1.0,
    };
    let bounds = Rect::new(8.0, 8.0, 64.0, 64.0);
    let mut list = DrawList::new();
    list.push(fret_render::DrawCmd::PushClip(ClipShape::new(
        bounds,
        Corners::all(4.0),
    )));
    list.push(fret_render::DrawCmd::PushLayer {
        bounds,
        opacity: 0.5,
        blend_mode: BlendMode::SrcOver,
        color_matrix: None,
    });
    list.push_icon(
        &Icon::new([IconPath::new("M2 2H22V22H2Z", IconStyle::Fill)]),
        Rect::new(16.0, 16.0, 24.0, 24.0),
        Color::WHITE,
    );
    list.push(fret_render::DrawCmd::PopLayer);
    list.push(fret_render::DrawCmd::PopClip);

    let stats = renderer
        .prepare(&mut state, &queue, &list, target, surface)
        .unwrap();
    assert_eq!((stats.glyph_instances, state.layer_count()), (1, 1));
    assert!(renderer.admission_geometry.transforms.is_empty());
    assert!(renderer.admission_geometry.clip_records.is_empty());

    renderer.set_gpu_admission_limits(super::GpuAdmissionLimits {
        max_clip_paths: 0,
        ..Default::default()
    });
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &list, target, surface),
        Err(RenderError::GpuAdmissionExceeded {
            resource: super::GpuAdmissionResource::ClipPaths,
            requested: 1,
            limit: 0,
        })
    ));
    assert!(state.prepared.is_some());
    assert_eq!(state.last_stats(), stats);
    assert_eq!(state.layer_count(), 1);
}
