//! Record prepared batches into an externally owned pass.

use std::sync::{Arc, PoisonError};

use fret_render::{BlendMode, ColorTransfer};

use super::layers::RecordTarget;
use super::resources::Globals;
use super::{
    BatchKey, BatchResources, IDENTITY, Matrix, RenderError, UiPassState, WgpuUiRenderer,
    ortho_projection,
};

impl WgpuUiRenderer {
    /// Records a screen overlay or offscreen surface using its prepared logical extent.
    /// `attachment_size` is the physical width and height of the active color attachment.
    /// Returns [`RenderError::StagingUploadNotSubmitted`] while a staging submission is pending.
    pub fn render_screen(
        &self,
        state: &UiPassState,
        pass: &mut wgpu::RenderPass<'_>,
        attachment_size: [u32; 2],
    ) -> Result<(), RenderError> {
        self.record(state, pass, attachment_size, None)
    }

    /// Records this state inside the caller's active pass with a caller-provided projection.
    /// For world panels pass the camera projection times view matrix and the actual viewport's
    /// attachment size, which can differ from the panel's local dimensions.
    /// A prepared state can be drawn with several projections in the same submission.
    /// Returns [`RenderError::StagingUploadNotSubmitted`] while a staging submission is pending.
    /// Custom hardware scissors use a full-sized, orthographic 2D viewport and reset to its extent.
    pub fn render_with_projection(
        &self,
        state: &UiPassState,
        pass: &mut wgpu::RenderPass<'_>,
        attachment_size: [u32; 2],
        projection: Matrix,
    ) -> Result<(), RenderError> {
        self.record(state, pass, attachment_size, Some(projection))
    }

    pub(super) fn check_recording_state(&self, state: &UiPassState) -> Result<(), RenderError> {
        if !Arc::ptr_eq(&self.id, &state.renderer_id) {
            return Err(RenderError::ForeignPassState);
        }
        if state
            .prepared
            .as_ref()
            .is_some_and(|frame| frame.awaiting_staging_submission)
        {
            return Err(RenderError::StagingUploadNotSubmitted);
        }
        Ok(())
    }

    pub(super) fn validate_attachment_size(&self, size: [u32; 2]) -> Result<(), RenderError> {
        let max = self.device.limits().max_texture_dimension_2d;
        if size.into_iter().all(|size| (1..=max).contains(&size)) {
            Ok(())
        } else {
            Err(RenderError::InvalidAttachmentExtent)
        }
    }

    fn record(
        &self,
        state: &UiPassState,
        pass: &mut wgpu::RenderPass<'_>,
        attachment_size: [u32; 2],
        projection: Option<Matrix>,
    ) -> Result<(), RenderError> {
        self.check_recording_state(state)?;
        let Some(frame) = &state.prepared else {
            return Ok(());
        };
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
            .is_some_and(|backdrop| !backdrop.is_prepared_for(attachment_size))
            || state.layers.as_ref().is_some_and(|layers| !layers.ready)
        {
            return Err(RenderError::LayersNotPrepared);
        }
        self.validate_attachment_size(attachment_size)?;
        let target = RecordTarget::root(state, frame, attachment_size, projection);
        self.record_batches(state, pass, target, 0..state.resources.len());
        Ok(())
    }

    pub(super) fn record_batches(
        &self,
        state: &UiPassState,
        pass: &mut wgpu::RenderPass<'_>,
        target: RecordTarget,
        batches: std::ops::Range<usize>,
    ) {
        let frame = state.prepared.as_ref().expect("prepared draw batches");
        let encoding = target.encoding();
        let srgb_display = frame.signature.target.color_format.is_srgb()
            || state.target_encoding == ColorTransfer::Srgb;
        let glyph_srgb = encoding == 1 || (encoding == 0 && target.is_layer && srgb_display);
        let mut globals = Globals {
            view_proj: target.view_proj,
            local_transform: IDENTITY,
            viewport_size: frame.viewport_size,
            attachment_size: target.pixels.size.map(|size| size as f32),
            scale_factor: frame.signature.scale,
            hdr_white_scale: target.white_scale(),
            flags: u32::from(encoding == 2) | (u32::from(glyph_srgb) << 1),
            primitive_aux_start: state.geometry.instances.extra_start(),
            glyph_tuning: [self.gamma.gamma, self.gamma.contrast],
            reserved: [0; 2],
        };
        let [width, height] = target.pixels.size;
        let mut uniforms = state
            .uniforms
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut active_transform = None;
        let mut active_pipeline = None;
        let mut active_scissor = None;
        let pipelines = &self.pipelines[&target.key];
        if !state.glyph_pins.pages.is_empty() {
            let pins = Arc::clone(&state.glyph_pins);
            pass.on_submitted_work_done(move || drop(pins));
        }
        let mut index = batches.start;
        while index < batches.end {
            let batch_index = index;
            let batch = &state.geometry.batcher.batches[index];
            let resources = &state.resources[index];
            index = self.next_batch(state, index);
            let mut layer_blend = None;
            let mut scene_layer = None;
            if let BatchResources::Layer(id) = *resources {
                let layer = &state.geometry.layers.draws[id];
                if layer.pixels.is_none() {
                    continue;
                }
                if layer.scene {
                    scene_layer = Some(layer.opacity);
                } else if layer.blend_mode != BlendMode::SrcOver {
                    layer_blend = Some(&self.layer_pipelines[&(target.key, layer.blend_mode)]);
                }
            }
            let BatchKey {
                pipeline,
                transform,
                scissor,
                vertex_count,
                ..
            } = batch.key;
            let scissor = match scissor {
                Some(rect) => {
                    let Some(rect) = target.pixels.scissor(rect) else {
                        continue;
                    };
                    Some(rect)
                }
                None => None,
            };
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
                    (&self.frame_layout, &state.frame_buffers),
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
                        if !texture.bind(pass) {
                            continue;
                        }
                        pass.set_pipeline(&pipelines[1]);
                    }
                    BatchResources::Glyph(binding) => {
                        pass.set_pipeline(&pipelines[2]);
                        pass.set_bind_group(1, binding, &[]);
                    }
                    BatchResources::External(texture) => {
                        if !texture.bind(pass) {
                            continue;
                        }
                        pass.set_pipeline(&pipelines[3]);
                    }
                    BatchResources::Backdrop(index) => {
                        pass.set_pipeline(
                            self.backdrop_pipelines
                                .as_ref()
                                .expect("backdrop pipelines")
                                .composite(target.key),
                        );
                        let backdrop = state.backdrop.as_ref().expect("backdrop state");
                        pass.set_bind_group(1, backdrop.binding(*index), &[]);
                    }
                    BatchResources::Layer(id) => {
                        let layer = state.layers.as_ref().expect("layer state").textures[*id]
                            .as_ref()
                            .expect("prepared layer texture");
                        if let Some(opacity) = scene_layer {
                            pass.set_pipeline(
                                self.backdrop_pipelines
                                    .as_ref()
                                    .expect("backdrop pipelines")
                                    .scene_layer(target.key),
                            );
                            let weight = f64::from(opacity);
                            pass.set_blend_constant(wgpu::Color {
                                r: weight,
                                g: weight,
                                b: weight,
                                a: weight,
                            });
                        } else {
                            pass.set_pipeline(
                                layer_blend.map_or(&pipelines[3], |blend| &blend.first),
                            );
                        }
                        pass.set_bind_group(1, &layer.binding, &[]);
                    }
                    BatchResources::Custom(material) => {
                        pass.set_pipeline(&material.pipeline);
                        let groups = material
                            .extra_groups
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        for (index, group) in groups.iter().enumerate() {
                            if let Some(group) = group {
                                pass.set_bind_group(index as u32 + 1, group, &[]);
                            }
                        }
                    }
                }
                active_pipeline = Some(pipeline);
            }
            pass.draw(
                0..vertex_count,
                state
                    .geometry
                    .instances
                    .range(batch_index, batch.end - batch.start),
            );
            if let Some(second) = layer_blend.and_then(|blend| blend.second.as_ref()) {
                pass.set_pipeline(second);
                pass.draw(
                    0..vertex_count,
                    state
                        .geometry
                        .instances
                        .range(batch_index, batch.end - batch.start),
                );
            }
        }
        if active_scissor.is_some() {
            pass.set_scissor_rect(0, 0, width, height);
        }
    }
}
