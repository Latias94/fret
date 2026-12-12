//! Prepare signatures, uploads, and pipeline resource resolution.

use std::{
    cell::Cell,
    num::NonZeroU64,
    sync::{Arc, PoisonError},
};

use crate::{FrameRingUpload, atlas::GlyphAtlas, batch::BatchBreak};
use fret_render::{
    BlendMode, DrawCmd, DrawList, FontResolver, MaterialId, Rect, TextureId, UiSurface,
    font_resolver,
};

use super::{
    BatchKey, BatchResources, Bounds, ClipState, FrameStats, Geometry, IDENTITY, Matrix,
    PassTargetKey, Pipeline, PrepareSignature, PreparedPass, RenderError, ResourceRevisions,
    UiPassState, WgpuUiRenderer,
    geometry::{quad_gradient, quad_pipeline},
    indexed_paint::{IndexedPaint, PaintUploads},
    instances::{
        QuadInstance, SCROLL_OVERSCAN, ScrollGroup, incremental_upload, split_scroll_pixels,
    },
    quad_style,
    resources::FrameBuffers,
    snap::screen_snap,
};

type ScrollOffsets<'a> = &'a [(usize, [f32; 2])];

/// Reusable staging resources owned by the caller.
/// Finish the belt before submitting the encoder and recall it after submission.
#[derive(Debug)]
pub struct InstanceUpload<'a> {
    /// Queue used for atlas and other frame uploads.
    pub queue: &'a wgpu::Queue,
    /// Encoder receiving the instance buffer copies.
    pub encoder: &'a mut wgpu::CommandEncoder,
    /// Staging belt providing the memory for those copies.
    pub belt: &'a mut wgpu::util::StagingBelt,
}

/// A prepared frame awaiting acknowledgement of its staging submission.
/// Confirm only after checking that the encoder was accepted, for example with
/// [`crate::submit_checked`]. Dropping or aborting a frame token leaves it dirty for retry.
#[derive(Debug)]
#[must_use = "submit the upload encoder and acknowledge its submission"]
pub struct StagingUploadToken<'a> {
    state: &'a mut UiPassState,
    paint_uploads: PaintUploads,
    atlas_uploads: AtlasUploads<'a>,
    kind: Option<StagedUpload>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagedUpload {
    Belt,
    Ring,
    ExtraView,
}

#[derive(Debug)]
enum AtlasUploads<'a> {
    None,
    Sandbox,
    Shared(&'a mut GlyphAtlas, &'a mut Option<Box<GlyphAtlas>>),
}

impl StagingUploadToken<'_> {
    /// Returns preparation statistics for the staged frame.
    pub fn stats(&self) -> FrameStats {
        self.state.last_stats()
    }

    /// Acknowledges an accepted submission. The caller must check submission errors
    /// first. wgpu can return an index even when it rejected the commands.
    pub fn submitted(self, _submission: &wgpu::SubmissionIndex) {
        self.confirm_submitted();
    }

    /// Publishes the staged uploads after the caller has verified submission acceptance.
    pub fn confirm_submitted(mut self) {
        std::mem::take(&mut self.paint_uploads).submitted(&mut self.state.paint_buffers);
        let atlases = match &mut self.atlas_uploads {
            AtlasUploads::None => None,
            AtlasUploads::Sandbox => self
                .state
                .sandbox
                .as_deref_mut()
                .map(|sandbox| (&mut sandbox.public, &mut sandbox.private)),
            AtlasUploads::Shared(public, private) => Some((&mut **public, &mut **private)),
        };
        if let Some((public, private)) = atlases {
            public.uploads_submitted();
            if let Some(private) = private {
                private.uploads_submitted();
            }
        }
        if matches!(
            self.kind.take(),
            Some(StagedUpload::Ring | StagedUpload::ExtraView)
        ) {
            self.state
                .uniforms
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .submit_views();
        }
        if let Some(frame) = &mut self.state.prepared {
            frame.awaiting_staging_submission = false;
        }
    }

    /// Rejects this upload. Discard its encoder if it was never submitted.
    pub fn abort(self) {}
}

impl Drop for StagingUploadToken<'_> {
    fn drop(&mut self) {
        if let Some(kind) = self.kind {
            if kind != StagedUpload::Belt {
                self.state
                    .uniforms
                    .get_mut()
                    .unwrap_or_else(PoisonError::into_inner)
                    .discard_pending_views();
            }
            if kind != StagedUpload::ExtraView {
                self.state.clear_glyph_pins();
            }
            if let Some(frame) = &mut self.state.prepared {
                frame.awaiting_staging_submission = kind != StagedUpload::ExtraView;
            }
        }
    }
}

enum PrepareUploads<'a> {
    Queued(&'a wgpu::Queue),
    Belt(InstanceUpload<'a>),
    Ring {
        upload: FrameRingUpload<'a>,
        atlas_staged: bool,
    },
}

impl PrepareUploads<'_> {
    fn queue(&self) -> Option<&wgpu::Queue> {
        match self {
            Self::Queued(queue) => Some(queue),
            Self::Belt(upload) => Some(upload.queue),
            Self::Ring { .. } => None,
        }
    }

    fn buffer(
        &mut self,
        buffer: &wgpu::Buffer,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), RenderError> {
        let size = NonZeroU64::new(bytes.len() as u64).ok_or(RenderError::InstanceUploadFailed)?;
        match self {
            Self::Queued(queue) => queue
                .write_buffer_with(buffer, offset, size)
                .ok_or(RenderError::InstanceUploadFailed)?
                .slice(..)
                .copy_from_slice(bytes),
            Self::Belt(upload) => upload
                .belt
                .write_buffer(upload.encoder, buffer, offset, size)
                .slice(..)
                .copy_from_slice(bytes),
            Self::Ring { upload, .. } => {
                upload
                    .ring
                    .copy_buffer(upload.encoder, buffer, offset, bytes)?
            }
        }
        Ok(())
    }

    fn atlas(&mut self, atlas: &mut GlyphAtlas) -> Result<u64, RenderError> {
        if let Self::Ring {
            upload,
            atlas_staged,
        } = self
        {
            let bytes = atlas.stage_uploads(|texture, extent, _, bytes| {
                upload
                    .ring
                    .copy_texture(upload.encoder, texture, extent, bytes)?;
                Ok(())
            })?;
            *atlas_staged |= bytes != 0;
            Ok(bytes)
        } else if let Some(queue) = self.queue() {
            atlas.flush(queue)
        } else {
            Err(RenderError::InstanceUploadFailed)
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
        self.prepare_queued(state, queue, (draw_list, &[]), (target, surface), fonts)
    }

    /// Prepares the overscanned stream from scroll-aware paint extraction for `render_screen`.
    /// Each offset gives the command index of an anchored `PushTransform` and its current
    /// logical translation. Use ordinary prepare for a visible fallback stream.
    pub fn prepare_with_scroll_offsets(
        &mut self,
        state: &mut UiPassState,
        queue: &wgpu::Queue,
        (list, offsets): (&DrawList, &[(usize, [f32; 2])]),
        target: PassTargetKey,
        surface: UiSurface,
    ) -> Result<FrameStats, RenderError> {
        self.prepare_queued(
            state,
            queue,
            (list, offsets),
            (target, surface),
            &font_resolver(|_| None),
        )
    }

    fn prepare_queued(
        &mut self,
        state: &mut UiPassState,
        queue: &wgpu::Queue,
        source: (&DrawList, ScrollOffsets<'_>),
        target: (PassTargetKey, UiSurface),
        fonts: &impl FontResolver,
    ) -> Result<FrameStats, RenderError> {
        let (stats, paint_uploads) = self.prepare_frame(
            state,
            source,
            target,
            fonts,
            &mut PrepareUploads::Queued(queue),
        )?;
        paint_uploads.submitted(&mut state.paint_buffers);
        Ok(stats)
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
        self.prepare_staged(state, (draw_list, &[]), (target, surface), fonts, upload)
    }

    /// Records a scroll-aware frame's uploads into the caller's staging encoder.
    /// Submit and acknowledge the encoder as for [`Self::prepare_with_staging`].
    pub fn prepare_scroll_with_staging<'state>(
        &mut self,
        state: &'state mut UiPassState,
        (list, offsets): (&DrawList, &[(usize, [f32; 2])]),
        target: PassTargetKey,
        surface: UiSurface,
        upload: InstanceUpload<'_>,
    ) -> Result<StagingUploadToken<'state>, RenderError> {
        self.prepare_staged(
            state,
            (list, offsets),
            (target, surface),
            &font_resolver(|_| None),
            upload,
        )
    }

    fn prepare_staged<'state>(
        &mut self,
        state: &'state mut UiPassState,
        source: (&DrawList, ScrollOffsets<'_>),
        target: (PassTargetKey, UiSurface),
        fonts: &impl FontResolver,
        upload: InstanceUpload<'_>,
    ) -> Result<StagingUploadToken<'state>, RenderError> {
        let (stats, paint_uploads) = self.prepare_frame(
            state,
            source,
            target,
            fonts,
            &mut PrepareUploads::Belt(upload),
        )?;
        let awaiting_submission = stats.instance_upload_bytes != 0;
        if let Some(frame) = &mut state.prepared {
            frame.awaiting_staging_submission = awaiting_submission;
        }
        Ok(StagingUploadToken {
            state,
            paint_uploads,
            atlas_uploads: AtlasUploads::None,
            kind: awaiting_submission.then_some(StagedUpload::Belt),
        })
    }

    /// Prepares instance, clip, indexed paint, atlas and screen uniform uploads using only the ring.
    /// Finish the ring on this encoder, submit it, and acknowledge the token before recording.
    /// For a different viewport or projection use [`Self::stage_view_with_ring`]. For backdrop
    /// prepasses use [`Self::prepare_layers_with_ring`] after acknowledging the upload.
    pub fn prepare_with_ring<'state>(
        &'state mut self,
        state: &'state mut UiPassState,
        draw_list: &DrawList,
        target: PassTargetKey,
        surface: UiSurface,
        fonts: &impl FontResolver,
        upload: FrameRingUpload<'_>,
    ) -> Result<StagingUploadToken<'state>, RenderError> {
        self.prepare_ring(state, (draw_list, &[]), (target, surface), fonts, upload)
    }

    /// Stages a scroll-aware frame, including changed scroll offsets, into an open ring.
    pub fn prepare_scroll_with_ring<'state>(
        &'state mut self,
        state: &'state mut UiPassState,
        (list, offsets): (&DrawList, &[(usize, [f32; 2])]),
        target: PassTargetKey,
        surface: UiSurface,
        upload: FrameRingUpload<'_>,
    ) -> Result<StagingUploadToken<'state>, RenderError> {
        self.prepare_ring(
            state,
            (list, offsets),
            (target, surface),
            &font_resolver(|_| None),
            upload,
        )
    }

    fn prepare_ring<'state>(
        &'state mut self,
        state: &'state mut UiPassState,
        source: (&DrawList, ScrollOffsets<'_>),
        target: (PassTargetKey, UiSurface),
        fonts: &impl FontResolver,
        upload: FrameRingUpload<'_>,
    ) -> Result<StagingUploadToken<'state>, RenderError> {
        upload.ring.check_device(&self.device)?;
        let mut uploads = PrepareUploads::Ring {
            upload,
            atlas_staged: false,
        };
        let (_, paint_uploads) = self.prepare_frame(state, source, target, fonts, &mut uploads)?;
        if let Some(frame) = &mut state.prepared {
            frame.awaiting_staging_submission = true;
        }
        self.stage_default_views(state, &mut |buffer, offset, bytes| {
            uploads.buffer(buffer, offset, bytes)
        })
        .inspect_err(|_| state.clear_glyph_pins())?;
        let atlas_uploads = if matches!(
            uploads,
            PrepareUploads::Ring {
                atlas_staged: true,
                ..
            }
        ) {
            if state.sandbox.is_some() {
                AtlasUploads::Sandbox
            } else {
                AtlasUploads::Shared(&mut self.atlas, &mut self.private_atlas)
            }
        } else {
            AtlasUploads::None
        };
        Ok(StagingUploadToken {
            state,
            paint_uploads,
            atlas_uploads,
            kind: Some(StagedUpload::Ring),
        })
    }

    /// Stages uniforms for an additional root view after ring preparation, for example a
    /// world-space projection. Match the attachment size and viewport supplied to [`crate::UiRenderPass`].
    /// The new extra view replaces the previous extra view. Recorded draws keep their
    /// uniform ranges until completion. Finish and confirm the upload before drawing.
    pub fn stage_view_with_ring<'state>(
        &self,
        state: &'state mut UiPassState,
        (attachment_size, viewport): ([u32; 2], [f32; 6]),
        projection: Option<Matrix>,
        upload: FrameRingUpload<'_>,
    ) -> Result<StagingUploadToken<'state>, RenderError> {
        self.check_recording_state(state)?;
        upload.ring.check_device(&self.device)?;
        self.stage_root_view(
            state,
            attachment_size,
            viewport,
            projection,
            &mut |buffer, offset, bytes| {
                upload
                    .ring
                    .copy_buffer(upload.encoder, buffer, offset, bytes)?;
                Ok(())
            },
        )?;
        if let Some(frame) = &mut state.prepared {
            frame.awaiting_staging_submission = true;
        }
        Ok(StagingUploadToken {
            state,
            paint_uploads: PaintUploads::default(),
            atlas_uploads: AtlasUploads::None,
            kind: Some(StagedUpload::ExtraView),
        })
    }

    fn prepare_frame(
        &mut self,
        state: &mut UiPassState,
        (list, offsets): (&DrawList, ScrollOffsets<'_>),
        (target, surface): (PassTargetKey, UiSurface),
        fonts: &impl FontResolver,
        uploads: &mut PrepareUploads<'_>,
    ) -> Result<(FrameStats, PaintUploads), RenderError> {
        if !Arc::ptr_eq(&state.renderer_id, &self.id) {
            return Err(RenderError::ForeignPassState);
        }
        let atlas_revision = if let Some(sandbox) = &state.sandbox {
            sandbox.public.revision()
        } else {
            self.atlas.collect_retired_pages();
            if let Some(private) = &mut self.private_atlas {
                private.collect_retired_pages();
            }
            self.atlas.revision()
        };
        let paint_payloads = list.paint_payloads();
        let signature = PrepareSignature {
            draw_list: list.cache_key(),
            paint_payloads: paint_payloads.map(fret_render::PaintPayloadBuffer::cache_key),
            logical_size: surface.logical_size(),
            scale: surface.scale_factor(),
            world_space: matches!(surface, UiSurface::WorldSpace3D { .. }),
            admission: self.admission_limits,
            sandbox: state.sandbox.as_ref().map(|sandbox| sandbox.quota),
            target,
        };
        let (width, height) = signature.logical_size;
        let viewport_size = [width * signature.scale, height * signature.scale];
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
            state.clear_glyph_pins();
            return Err(RenderError::InvalidSurface);
        }
        if (signature.world_space || signature.sandbox.is_some()) && !offsets.is_empty() {
            return Err(RenderError::UnsupportedDrawCommand);
        }
        if state.prepared.as_ref().is_some_and(|frame| {
            !frame.awaiting_staging_submission
                && !frame.unresolved_font
                && !frame.deferred_glyphs
                && frame.queue.as_ref() == uploads.queue()
                && frame.signature == signature
                && (!frame.consulted_atlas || frame.atlas_revision == atlas_revision)
                && self.resources_current(&state.revisions)
                && scroll_groups_match(&state.frame_buffers.scroll_groups, offsets)
        }) {
            let uploaded = if offsets.is_empty() {
                Ok(0)
            } else {
                upload_scroll_offsets(
                    &mut state.frame_buffers,
                    state.geometry.instances.extra_start(),
                    offsets,
                    signature.scale,
                    &mut |buffer, offset, bytes| uploads.buffer(buffer, offset, bytes),
                )
            };
            let uploaded = match uploaded {
                Ok(bytes) => bytes,
                Err(error) => {
                    state.prepared = None;
                    state.clear_glyph_pins();
                    return Err(error);
                }
            };
            let frame = state.prepared.as_mut().expect("reusable frame");
            frame.surface = surface;
            frame.whole_prepare_hit = offsets.is_empty();
            if self.refresh_texture_bindings(&mut state.revisions) {
                if let Some(layers) = &mut state.layers {
                    layers.ready = false;
                }
                if let Some(backdrop) = &mut state.backdrop {
                    backdrop.invalidate();
                }
            }
            state.last_stats.instance_upload_bytes = uploaded;
            state.last_stats.atlas_rasterizations = 0;
            state.last_stats.atlas_upload_bytes = 0;
            let eviction_limit = signature.admission.glyph_evictions(signature.sandbox);
            let (atlas, private) = self.frame_atlases(state.sandbox.as_deref_mut());
            atlas.begin_frame();
            atlas.max_evictions = eviction_limit;
            atlas.touch_pinned_pages(&state.glyph_pins.pages);
            if atlas.needs_trim() {
                atlas.trim_after_prepare();
            }
            if let Some(private) = private {
                private.begin_frame();
                private.max_evictions = private_eviction_limit(signature);
                private.touch_pinned_pages(&state.glyph_pins.pages);
                if private.needs_trim() {
                    private.trim_after_prepare();
                }
            }
            state.last_stats.glyph_evictions = atlas.evictions;
            state.last_stats.deferred_glyph_rasters = 0;
            state.last_stats.reset_prepasses();
            state.frame_buffers.observe_reuse();
            state.observe_retained_capacity(&self.device);
            return Ok((state.last_stats, PaintUploads::default()));
        }
        state
            .glyph_ink
            .begin_frame(signature.draw_list, atlas_revision);
        let mut pass = PreparedPass {
            queue: uploads.queue().cloned(),
            signature,
            surface,
            atlas_revision,
            consulted_atlas: false,
            awaiting_staging_submission: false,
            whole_prepare_hit: false,
            unresolved_font: false,
            deferred_glyphs: false,
            viewport_size,
            pixel_extent: viewport_size.map(|size| size.ceil() as u32),
            max_texture_dimension: self
                .device
                .limits()
                .max_texture_dimension_2d
                .min(signature.admission.max_attachment_dimension),
        };
        let previous = state.prepared.as_ref().is_some_and(|frame| {
            !frame.awaiting_staging_submission
                && !frame.unresolved_font
                && frame.queue.as_ref() == uploads.queue()
                && frame.signature.draw_list.id == signature.draw_list.id
                && frame.signature.draw_list.font_scope == signature.draw_list.font_scope
                && frame.signature.logical_size == signature.logical_size
                && frame.signature.scale == signature.scale
                && frame.signature.world_space == signature.world_space
                && frame.signature.admission == signature.admission
                && frame.signature.target == signature.target
                && (!frame.consulted_atlas || frame.atlas_revision == atlas_revision)
                && self.resources_current(&state.revisions)
        });
        let unresolved_font = Cell::new(false);
        let resolve = |id| {
            let source = fonts.resolve_font(id);
            if source.is_none() {
                unresolved_font.set(true);
            }
            source
        };
        if let Some(sandbox) = &mut state.sandbox {
            self.validate_attachment_size(pass.pixel_extent)?;
            self.validate_target(target)?;
            sandbox.public.begin_frame();
            if let Some(private) = &mut sandbox.private {
                private.begin_frame();
            }
        }
        let (admitted, mut admitted_pins) = if offsets.is_empty() {
            match self.preflight_compositing(state, list, &mut pass, &resolve)? {
                Some((stats, pins)) => (Some(stats), Some(pins)),
                None => (None, None),
            }
        } else {
            (None, None)
        };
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
            state.clear_glyph_pins();
            return Err(error);
        }
        if signature.sandbox.is_none() {
            self.atlas.begin_frame();
            self.atlas.max_evictions = signature.admission.glyph_evictions(None);
            if let Some(private) = &mut self.private_atlas {
                private.begin_frame();
                private.max_evictions = private_eviction_limit(signature);
            }
        }
        // Recorded passes keep the old pin set until their GPU work completes.
        state.clear_glyph_pins();
        let pins = &mut Arc::get_mut(&mut state.glyph_pins)
            .expect("unique frame glyph pins")
            .pages;
        if let Some(mut preflight_pins) = admitted_pins.take() {
            if let Some(sandbox) = &mut state.sandbox {
                std::mem::swap(pins, &mut preflight_pins);
                sandbox.public.touch_pinned_pages(pins);
                if let Some(private) = &mut sandbox.private {
                    private.touch_pinned_pages(pins);
                }
            } else {
                preflight_pins.clear();
            }
            if preflight_pins.capacity() <= super::MAX_GLYPH_PIN_SCRATCH_CAP {
                self.glyph_pin_scratch = preflight_pins;
            }
        }
        let geometry = &mut state.geometry;
        let groups = &mut state.frame_buffers.scroll_groups;
        groups.clear();
        let mut stats = match admitted {
            Some(stats) => Ok(stats),
            None if !offsets.is_empty() => {
                geometry.collect_scroll_quads(list, &pass, groups, offsets)
            }
            None => self.collect(
                geometry,
                list,
                (&mut pass, state.layers.as_deref()),
                &mut state.revisions,
                &resolve,
                Some((pins, state.sandbox.as_deref_mut(), &mut state.glyph_ink)),
            ),
        }
        .inspect_err(|_| {
            geometry.batcher.invalidate();
            pins.clear();
        })?;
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
        let limits = self.device.limits();
        let limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size)
            .min(usize::MAX as u64);
        let buffers = &mut state.frame_buffers;
        let size = geometry.instances.pack_for_upload(
            &geometry.batcher,
            previous.then_some(&buffers.uploads),
            limit,
        );
        let clips = bytemuck::cast_slice(&geometry.gpu_clips);
        let clip_bytes = std::mem::size_of_val(geometry.gpu_clips.as_slice()) as u64;
        if size > limit || clip_bytes > limit {
            pins.clear();
            return Err(RenderError::InstanceBufferFull);
        }
        let [instances_resized, clips_resized] =
            buffers.grow(&self.device, size, clip_bytes, limit);
        state
            .uniforms
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .update_geometry(&geometry.transforms, instances_resized || clips_resized);
        // An indexed paint revision can change while its instance words stay identical.
        let incremental =
            previous && (signature.paint_payloads.is_some() || incremental_upload(size));
        geometry.instances.stage(
            &geometry.batcher,
            &mut buffers.uploads,
            incremental && !instances_resized,
        );
        buffers
            .uploads
            .clips
            .stage(clips, incremental && !clips_resized);
        stats.instance_upload_bytes = upload_ranges(buffers, &mut |buffer, offset, bytes| {
            uploads.buffer(buffer, offset, bytes)
        })
        .inspect_err(|_| pins.clear())?;
        pass.unresolved_font = unresolved_font.get();
        let (atlas, private) = self.frame_atlases(state.sandbox.as_deref_mut());
        stats.glyph_evictions = trim_frame_atlases(atlas, private.as_deref_mut(), signature);
        stats.atlas_rasterizations = atlas.rasterizations;
        stats.atlas_upload_bytes = uploads.atlas(atlas).inspect_err(|_| pins.clear())?;
        stats.deferred_glyph_rasters = atlas.deferred;
        pass.deferred_glyphs = atlas.deferred != 0;
        if let Some(private) = private {
            uploads.atlas(private).inspect_err(|_| pins.clear())?;
            pass.deferred_glyphs |= private.deferred != 0;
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
        let mut indexed_paint = [false; 2];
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
                Pipeline::GradientQuad => {
                    indexed_paint[IndexedPaint::Gradient as usize] = true;
                    BatchResources::Quad
                }
                Pipeline::Glyph(page) | Pipeline::PrivateGlyph(page) => {
                    let (public, private) = state
                        .sandbox
                        .as_ref()
                        .map_or((&self.atlas, self.private_atlas.as_deref()), |sandbox| {
                            (&sandbox.public, sandbox.private.as_deref())
                        });
                    let atlas = if matches!(batch.key.pipeline, Pipeline::PrivateGlyph(_)) {
                        private.expect("prepared private glyph atlas")
                    } else {
                        public
                    };
                    let (binding, distance) = atlas.binding(page);
                    BatchResources::Glyph {
                        binding: binding.clone(),
                        distance,
                    }
                }
                Pipeline::Sprite(id) | Pipeline::BgImage(id) | Pipeline::External(id) => {
                    let id = TextureId(id);
                    state
                        .revisions
                        .textures
                        .get_mut(&id)
                        .expect("collected texture revision")
                        .binding
                        .get_or_insert_with(|| Arc::clone(&self.textures[&id]));
                    match batch.key.pipeline {
                        Pipeline::BgImage(_) => {
                            indexed_paint[IndexedPaint::BgImage as usize] = true;
                            BatchResources::Sprite(id)
                        }
                        Pipeline::Sprite(_) => BatchResources::Sprite(id),
                        _ => BatchResources::External(id),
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
            let cacheable = !signature.world_space
                && target.depth_format().is_none()
                && backdrop_ct == 0
                && matches!(geometry.layers.draws.as_slice(), [layer]
                    if layer.parent == 0 && layer.pixels.is_some()
                        && layer.blend_mode == fret_render::BlendMode::SrcOver && !layer.is_filtered())
                && state.resources.iter().all(|resource| {
                    matches!(resource, BatchResources::Quad | BatchResources::Layer(0))
                });
            layers.resize(geometry.layers.count(), cacheable);
            layers.retire_replaced(&geometry.layers.draws);
        }
        let paint_uploads = self
            .stage_paint(
                &mut state.paint_buffers,
                indexed_paint,
                paint_payloads,
                &limits,
                &mut |buffer, offset, bytes| uploads.buffer(buffer, offset, bytes),
            )
            .inspect_err(|_| {
                pins.clear();
                state.resources.clear();
                state.revisions.textures.clear();
            })?;
        stats.instance_upload_bytes += paint_uploads.bytes;
        state.pipeline_pins = [Some(target), layer_target]
            .map(|key| key.map(|key| Arc::clone(self.pipeline_owners.entry(key).or_default())));
        state.prepared = Some(pass);
        state.last_stats = stats;
        state.observe_retained_capacity(&self.device);
        Ok((stats, paint_uploads))
    }

    fn preflight_compositing<'a>(
        &mut self,
        state: &mut UiPassState,
        list: &DrawList,
        pass: &mut PreparedPass,
        fonts: &impl Fn(u32) -> Option<fret_render::FontSource<'a>>,
    ) -> Result<Option<(FrameStats, Vec<crate::atlas::GlyphPagePin>)>, RenderError> {
        if pass.signature.sandbox.is_none()
            && !super::admission::needs_compositing_preflight(
                list,
                pass,
                state.layers.as_deref(),
                state.backdrop.is_some(),
            )
        {
            return Ok(None);
        }
        let mut geometry = std::mem::take(&mut self.admission_geometry);
        let mut revisions = std::mem::take(&mut self.admission_revisions);
        revisions.textures.clear();
        revisions.materials.clear();
        let mut pins = std::mem::take(&mut self.glyph_pin_scratch);
        pins.clear();
        let glyphs = state
            .sandbox
            .as_deref_mut()
            .map(|sandbox| (&mut pins, Some(sandbox), &mut state.glyph_ink));
        let checked = self
            .collect(
                &mut geometry,
                list,
                (pass, state.layers.as_deref()),
                &mut revisions,
                fonts,
                glyphs,
            )
            .and_then(|stats| {
                super::admission::admit_attachments(&geometry, pass, state.backdrop.as_deref())?;
                if let Some(quota) = pass.signature.sandbox {
                    super::admission::admit_sandbox(
                        &geometry,
                        pass,
                        quota,
                        state.backdrop.as_deref(),
                    )?;
                    if !self.capabilities.backdrop && !geometry.backdrops.is_empty() {
                        return Err(RenderError::UnsupportedBackdropTarget);
                    }
                    if self.isolated_layer_target().is_none() && geometry.layers.active_count > 0 {
                        return Err(RenderError::UnsupportedLayerTarget);
                    }
                }
                Ok(stats)
            });
        let result = match checked {
            Ok(stats)
                if pass.signature.sandbox.is_some()
                    || (list.glyphs().is_empty() && list.icons().is_empty()) =>
            {
                std::mem::swap(&mut geometry, &mut state.geometry);
                std::mem::swap(&mut revisions, &mut state.revisions);
                Ok(Some((stats, std::mem::take(&mut pins))))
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
            Err(error) if pass.signature.sandbox.is_some() => {
                geometry.batcher.invalidate();
                Err(error)
            }
            Err(_) => {
                // Let the normal collection path preserve its error ordering and invalidation.
                geometry.batcher.invalidate();
                Ok(None)
            }
        };
        pins.clear();
        if pins.capacity() <= super::MAX_GLYPH_PIN_SCRATCH_CAP {
            self.glyph_pin_scratch = pins;
        }
        revisions.textures.clear();
        self.admission_geometry = geometry;
        self.admission_revisions = revisions;
        result
    }

    fn frame_atlases<'a>(
        &'a mut self,
        sandbox: Option<&'a mut super::admission::SandboxPass>,
    ) -> (
        &'a mut crate::atlas::GlyphAtlas,
        &'a mut Option<Box<crate::atlas::GlyphAtlas>>,
    ) {
        match sandbox {
            Some(sandbox) => (&mut sandbox.public, &mut sandbox.private),
            None => (&mut self.atlas, &mut self.private_atlas),
        }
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

fn trim_frame_atlases(
    atlas: &mut GlyphAtlas,
    private: Option<&mut GlyphAtlas>,
    signature: PrepareSignature,
) -> u32 {
    let limit = signature.admission.glyph_evictions(signature.sandbox);
    atlas.max_evictions = limit;
    atlas.trim_after_prepare();
    if let Some(private) = private {
        private.max_evictions = private_eviction_limit(signature);
        private.trim_after_prepare();
    }
    atlas.evictions
}

pub(super) fn private_eviction_limit(signature: PrepareSignature) -> u32 {
    if signature.sandbox.is_some() {
        0
    } else {
        signature.admission.glyph_evictions(None)
    }
}

fn upload_ranges(
    buffers: &FrameBuffers,
    upload: &mut impl FnMut(&wgpu::Buffer, u64, &[u8]) -> Result<(), RenderError>,
) -> Result<u64, RenderError> {
    let mut size = 0;
    for (buffer, data) in [
        (&buffers.instances, &buffers.uploads.instances),
        (&buffers.clips, &buffers.uploads.clips),
    ] {
        for (offset, bytes) in data.writes() {
            upload(buffer, offset, bytes)?;
            size += bytes.len() as u64;
        }
    }
    Ok(size)
}

fn scroll_groups_match(groups: &[ScrollGroup], offsets: ScrollOffsets<'_>) -> bool {
    groups.len() == offsets.len()
        && groups
            .iter()
            .zip(offsets)
            .all(|(group, (command, _))| group.command == *command)
}

fn upload_scroll_offsets(
    buffers: &mut FrameBuffers,
    start: u32,
    offsets: ScrollOffsets<'_>,
    scale: f32,
    upload: &mut impl FnMut(&wgpu::Buffer, u64, &[u8]) -> Result<(), RenderError>,
) -> Result<u64, RenderError> {
    let data = &mut buffers.uploads;
    data.instances
        .update_scroll_offsets(start, &buffers.scroll_groups, offsets, scale)?;
    data.clips.dirty.clear();
    upload_ranges(buffers, upload)
}

impl Geometry {
    // Regular collection culls and elides clips at one pose. A moving quad needs its
    // entire swept clip intersection for ordering and a stationary GPU clip handle.
    fn collect_scroll_quads(
        &mut self,
        list: &DrawList,
        pass: &PreparedPass,
        groups: &mut Vec<ScrollGroup>,
        offsets: ScrollOffsets<'_>,
    ) -> Result<FrameStats, RenderError> {
        self.batcher.begin();
        self.instances.clear();
        self.instances.reserve_scroll_offsets(offsets.len());
        self.gpu_clips.clear();
        self.clips.clear();
        self.clip_records.clear();
        self.polygon_planes.clear();
        self.transforms.clear();
        self.transforms.push(IDENTITY);
        self.transform_ids.clear();
        self.transform_stack.clear();
        self.layers.clear();
        self.backdrops.clear();
        self.render_slots.clear();
        let (width, height) = pass.signature.logical_size;
        let scale = pass.signature.scale;
        let mut clip = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, width, height)));
        let mut transform = 0;
        let mut group_depth = None;
        let mut stats = FrameStats::default();
        for (index, cmd) in list.commands().iter().enumerate() {
            let next = offsets.get(groups.len()).filter(|entry| entry.0 == index);
            if next.is_some() && !matches!(cmd, DrawCmd::PushTransform(_)) {
                return Err(RenderError::InvalidDrawPayload);
            }
            let matrix = self.transforms[transform];
            let snap = screen_snap(scale, matrix, list.pixel_origin());
            match *cmd {
                DrawCmd::PushTransform(id) if group_depth.is_none() => {
                    if list.transform_snap(id) != Some(fret_render::SnapMode::Pixel) {
                        return Err(RenderError::UnsupportedDrawCommand);
                    }
                    let anchor =
                        translation(*list.transform(id).ok_or(RenderError::InvalidDrawPayload)?)
                            .ok_or(RenderError::UnsupportedDrawCommand)?;
                    let parent = [matrix[3][0], matrix[3][1]];
                    if let Some(&(_, offset)) = next {
                        let group = ScrollGroup {
                            command: index,
                            parent,
                            anchor,
                        };
                        let word = group
                            .offset_word(offset, scale)
                            .ok_or(RenderError::InvalidDrawPayload)?;
                        self.instances.set_scroll_offset(groups.len(), word);
                        groups.push(group);
                        group_depth = Some(self.transform_stack.len() + 1);
                    }
                    let mut world = IDENTITY;
                    world[3][0] = parent[0] + anchor[0];
                    world[3][1] = parent[1] + anchor[1];
                    if !world[3].into_iter().all(f32::is_finite) {
                        return Err(RenderError::InvalidDrawPayload);
                    }
                    self.transform_stack
                        .push((transform, fret_render::SnapMode::Pixel));
                    transform = if world == IDENTITY {
                        0
                    } else {
                        let key = bytemuck::cast::<Matrix, [u32; 16]>(world);
                        *self.transform_ids.entry(key).or_insert_with(|| {
                            let id = self.transforms.len();
                            self.transforms.push(world);
                            id
                        })
                    };
                }
                DrawCmd::PopTransform => {
                    if group_depth == Some(self.transform_stack.len()) {
                        group_depth = None;
                    }
                    transform = self
                        .transform_stack
                        .pop()
                        .ok_or(RenderError::UnbalancedDrawList)?
                        .0;
                }
                DrawCmd::PushClip(clip_shape) if group_depth.is_none() => {
                    self.clips.push(clip);
                    clip = self.clip_shape(
                        clip,
                        list.resolve_clip(clip_shape, snap)
                            .ok_or(RenderError::InvalidDrawPayload)?,
                        transform,
                        Some(scale),
                        pass.signature.admission.max_clip_paths,
                    )?;
                    stats.clip_changes += 1;
                }
                DrawCmd::PopClip if group_depth.is_none() => {
                    clip = self.clips.pop().ok_or(RenderError::UnbalancedDrawList)?;
                    stats.clip_changes += 1;
                }
                DrawCmd::SdfQuad {
                    bounds,
                    fill,
                    border_width,
                    paint,
                    opacity,
                } => {
                    let gradient = quad_gradient(list, paint)?;
                    let paint = paint
                        .map(|id| {
                            list.quad_paint(id)
                                .copied()
                                .ok_or(RenderError::InvalidDrawPayload)
                        })
                        .transpose()?
                        .unwrap_or_default();
                    if paint.decoration.is_some() {
                        return Err(RenderError::UnsupportedDrawCommand);
                    }
                    let moving = group_depth.is_some();
                    let snapped = snap.map_or(bounds, |snap| snap.rect(bounds));
                    let border_width = snap.map_or(border_width, |snap| snap.border(border_width));
                    let style = quad_style::pack_quad_style(
                        paint.border_color,
                        border_width,
                        paint.corners,
                        opacity,
                        None,
                        snap,
                        moving || transform != 0,
                    );
                    let swept = |bounds: Bounds, margin: [f32; 2]| {
                        Bounds {
                            min: std::array::from_fn(|axis| {
                                bounds.min[axis] + matrix[3][axis] - margin[axis]
                            }),
                            max: std::array::from_fn(|axis| {
                                bounds.max[axis] + matrix[3][axis] + margin[axis]
                            }),
                        }
                        .intersection(clip.rect)
                    };
                    let Some(local) = style.padded_bounds(snapped, scale, &matrix) else {
                        continue;
                    };
                    let overscan = if moving {
                        (SCROLL_OVERSCAN + 2.0) / scale
                    } else {
                        0.0
                    };
                    let visible = swept(local, [overscan; 2]);
                    if visible.is_empty() {
                        continue;
                    }
                    let ordering = if moving || transform != 0 {
                        swept(
                            Bounds::from_rect(snapped),
                            [snapped.width, snapped.height]
                                .map(|size| overscan + (size * 0.25).clamp(1.0, 32.0)),
                        )
                    } else {
                        visible
                    };
                    let pipeline = quad_pipeline(style.effects, gradient);
                    let mut effects = style.effects;
                    let (bounds, group, clip) = if moving {
                        let edges = [
                            bounds.x,
                            bounds.y,
                            bounds.x + bounds.width,
                            bounds.y + bounds.height,
                        ];
                        let (high, low) = split_scroll_pixels(edges, scale);
                        if !high.into_iter().all(f32::is_finite) {
                            return Err(RenderError::InvalidDrawPayload);
                        }
                        effects[0] = f32::from_bits(self.instances.extra(&low));
                        (
                            bytemuck::cast(high),
                            groups.len() as u32,
                            self.materialize_clip(clip.chain),
                        )
                    } else {
                        (snapped, 0, self.materialize_clip_for_bounds(clip, ordering))
                    };
                    let contour = style
                        .contour
                        .as_ref()
                        .map_or(0, |record| self.instances.extra(record));
                    let key = BatchKey::quad(pipeline, if moving { 0 } else { transform });
                    self.batcher
                        .push_with_visible_bounds(key, ordering, visible);
                    self.instances.push(&QuadInstance {
                        bounds,
                        fill: QuadInstance::fill_word(fill, gradient),
                        effects,
                        meta: [clip, contour, 0, group],
                    });
                    stats.quad_instances += 1;
                }
                _ => return Err(RenderError::UnsupportedDrawCommand),
            }
        }
        if !self.clips.is_empty() || !self.transform_stack.is_empty() {
            return Err(RenderError::UnbalancedDrawList);
        }
        if groups.len() != offsets.len() {
            return Err(RenderError::InvalidDrawPayload);
        }
        Ok(stats)
    }
}

fn translation(matrix: Matrix) -> Option<[f32; 2]> {
    (matrix[..3] == IDENTITY[..3]
        && matrix[3][2..] == IDENTITY[3][2..]
        && matrix[3].into_iter().all(f32::is_finite))
    .then_some([matrix[3][0], matrix[3][1]])
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn warmed_hud_fill_update_reuses_batch_and_upload_storage() {
    use crate::{StagingRing, staging::tests::RawCopyBaseline};
    use fret_render::{Color, Rect};

    const SIDE: usize = 100;
    const QUADS: usize = SIDE * SIDE;
    const SAMPLES: usize = 200;
    let (adapter, device, queue) = super::noop_device();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm)
        .with_depth_format(wgpu::TextureFormat::Depth32Float);
    let surface = UiSurface::Offscreen {
        width: 800.0,
        height: 800.0,
        scale_factor: 1.0,
    };
    let mut list = DrawList::new();
    for index in 0..QUADS {
        list.push_quad(
            Rect::new(
                (index % SIDE) as f32 * 8.0,
                (index / SIDE) as f32 * 8.0,
                8.0,
                8.0,
            ),
            Color::BLACK,
            Default::default(),
            1.0,
            Default::default(),
        );
    }
    let mut ring = StagingRing::new(&device);
    let mut frame = |state: &mut UiPassState, ring: &mut StagingRing, color| {
        let DrawCmd::SdfQuad { fill, .. } = &mut list.commands_mut()[QUADS - 1] else {
            unreachable!();
        };
        *fill = color;
        let mut encoder = device.create_command_encoder(&Default::default());
        ring.begin_frame().unwrap();
        let token = renderer
            .prepare_with_ring(
                state,
                &list,
                target,
                surface,
                &font_resolver(|_| None),
                FrameRingUpload {
                    encoder: &mut encoder,
                    ring,
                },
            )
            .unwrap();
        let stats = token.stats();
        ring.finish(&mut encoder).unwrap();
        queue.submit([encoder.finish()]);
        token.confirm_submitted();
        ring.recall().unwrap();
        assert_eq!((stats.quad_instances, stats.draw_calls), (QUADS as u32, 1));
        stats.instance_upload_bytes
    };
    frame(&mut state, &mut ring, Color::BLACK);
    assert_eq!(frame(&mut state, &mut ring, Color::WHITE), 16);
    let dst = state.frame_buffers.instances.clone();
    let (offset, bytes) = {
        let mut writes = state.frame_buffers.uploads.instances.writes();
        let (offset, bytes) = writes.next().unwrap();
        let bytes: [u8; 16] = bytes.try_into().unwrap();
        assert!(writes.next().is_none());
        (offset, bytes)
    };
    let baseline = RawCopyBaseline::for_warm_chunk(&ring);
    let raw_frame = || baseline.frame(&device, &queue, (&dst, offset), &bytes);
    raw_frame();
    for sample in 0..SAMPLES {
        let raw = allocation_counter::measure(raw_frame);
        let actual = allocation_counter::measure(|| {
            let fill = if sample.is_multiple_of(2) {
                Color::BLACK
            } else {
                Color::WHITE
            };
            assert_eq!(frame(&mut state, &mut ring, fill), 16);
        });
        assert_eq!(actual.bytes_total, raw.bytes_total, "HUD frame {sample}");
        assert_eq!(actual.count_total, raw.count_total, "HUD frame {sample}");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn scroll_uploads_only_changed_groups_inside_overscan() {
    let (adapter, device, queue) = super::noop_device();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
    renderer
        .pipelines
        .insert(target, renderer.shaders.pipelines(&device, target));
    let mut state = renderer.create_pass_state();
    let surface = UiSurface::Offscreen {
        width: 128.0,
        height: 128.0,
        scale_factor: 1.0,
    };
    let mut list = DrawList::new();
    for left in [8.0, 64.0] {
        list.push_transform(IDENTITY);
        list.push_quad(
            Rect::new(left, 191.5, 30.0, 18.0),
            fret_render::Color::WHITE,
            Default::default(),
            1.0,
            Default::default(),
        );
        list.push(DrawCmd::PopTransform);
    }
    for (first, second, expected_bytes) in [
        (0.0, 0.0, 192),
        (-16.125, 0.0, 16),
        (-256.0, -22.5, 32),
        (-256.0, -22.5, 0),
    ] {
        let offsets = [(0, [0.0, first]), (3, [0.0, second])];
        let stats = renderer
            .prepare_with_scroll_offsets(&mut state, &queue, (&list, &offsets), target, surface)
            .unwrap();
        assert_eq!(stats.quad_instances, 2);
        assert_eq!(stats.instance_upload_bytes, expected_bytes);
        assert_eq!(stats.atlas_rasterizations, 0);
        queue.submit([]);
    }
    let outside = [(0, [0.0, -256.5]), (3, [0.0, -22.5])];
    assert!(matches!(
        renderer.prepare_with_scroll_offsets(
            &mut state,
            &queue,
            (&list, &outside),
            target,
            surface
        ),
        Err(RenderError::InvalidDrawPayload)
    ));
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
