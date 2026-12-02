//! Record prepared batches into an externally owned pass.

use std::sync::{Arc, PoisonError};

use fret_render::{BlendMode, ColorTransfer};

use super::layers::RecordTarget;
use super::uniforms::Globals;
use super::{
    BatchKey, BatchResources, IDENTITY, Matrix, PassTargetKey, RenderError, TextureLease,
    UiPassState, WgpuUiRenderer, ortho_projection,
};
use crate::atlas::GlyphPins;

/// Records one or more surfaces into a caller-owned pass and retains their resources together.
/// Keep one wrapper alive for the whole pass. Drop it before resuming engine commands.
#[derive(Debug)]
pub struct UiRenderPass<'pass, 'encoder> {
    pass: &'pass mut wgpu::RenderPass<'encoder>,
    size: [u32; 2],
    scissor: [u32; 4],
    retained: PassResources,
    #[cfg(test)]
    completed_fences: Option<Arc<std::sync::atomic::AtomicUsize>>,
}

#[derive(Debug, Default)]
struct PassResources {
    uniforms: Vec<Arc<()>>,
    glyphs: Vec<Arc<GlyphPins>>,
    textures: Vec<TextureLease>,
}

fn retain<T: ?Sized>(list: &mut Vec<Arc<T>>, resource: Arc<T>) {
    if !list.iter().any(|item| Arc::ptr_eq(item, &resource)) {
        list.push(resource);
    }
}

impl<'pass, 'encoder> UiRenderPass<'pass, 'encoder> {
    pub fn new(pass: &'pass mut wgpu::RenderPass<'encoder>, [width, height]: [u32; 2]) -> Self {
        Self {
            pass,
            size: [width, height],
            scissor: [0, 0, width, height],
            retained: PassResources::default(),
            #[cfg(test)]
            completed_fences: None,
        }
    }

    /// Supplies the scissor already set by the caller. Fret intersects with and restores it.
    #[must_use]
    pub fn with_scissor(mut self, scissor: [u32; 4]) -> Self {
        self.scissor = scissor;
        self
    }
}

impl Drop for UiRenderPass<'_, '_> {
    fn drop(&mut self) {
        let retained = std::mem::take(&mut self.retained);
        if !retained.uniforms.is_empty()
            || !retained.glyphs.is_empty()
            || !retained.textures.is_empty()
        {
            #[cfg(test)]
            let completed = self.completed_fences.take();
            self.pass.on_submitted_work_done(move || {
                drop(retained);
                #[cfg(test)]
                if let Some(count) = completed {
                    count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
    }
}

fn intersect_scissor(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let [x, y] = [a[0].max(b[0]), a[1].max(b[1])];
    let right = a[0].saturating_add(a[2]).min(b[0].saturating_add(b[2]));
    let bottom = a[1].saturating_add(a[3]).min(b[1].saturating_add(b[3]));
    (right > x && bottom > y).then(|| [x, y, right - x, bottom - y])
}

pub(super) fn screen_projection((width, height): (f32, f32), target: PassTargetKey) -> Matrix {
    let mut projection = ortho_projection(width, height);
    projection[2] = [0.0; 4];
    projection[3][2] = target.screen_depth();
    projection
}

impl WgpuUiRenderer {
    /// Records a screen overlay or offscreen surface using its prepared logical extent.
    /// Returns [`RenderError::StagingUploadNotSubmitted`] while a staging submission is pending.
    pub fn render_screen(
        &self,
        state: &UiPassState,
        pass: &mut UiRenderPass<'_, '_>,
    ) -> Result<(), RenderError> {
        self.record(state, pass, None)
    }

    /// Records this state inside the caller's active pass with a caller-provided projection.
    /// For world panels pass the camera projection times view matrix and the actual viewport's
    /// attachment size, which can differ from the panel's local dimensions.
    /// A prepared state can be drawn with several projections in the same submission.
    /// Returns [`RenderError::StagingUploadNotSubmitted`] while a staging submission is pending.
    /// Custom hardware scissors require an orthographic 2D viewport.
    pub fn render_with_projection(
        &self,
        state: &UiPassState,
        pass: &mut UiRenderPass<'_, '_>,
        projection: Matrix,
    ) -> Result<(), RenderError> {
        self.record(state, pass, Some(projection))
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
        pass: &mut UiRenderPass<'_, '_>,
        projection: Option<Matrix>,
    ) -> Result<(), RenderError> {
        self.check_recording_state(state)?;
        let attachment_size = pass.size;
        let Some(frame) = &state.prepared else {
            return Ok(());
        };
        let projection = match projection {
            Some(matrix) => matrix,
            None if frame.signature.world_space => return Err(RenderError::ProjectionRequired),
            None => screen_projection(frame.signature.logical_size, frame.signature.target),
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
        self.record_batches(state, pass, target, 0..state.resources.len())
    }

    pub(super) fn record_batches(
        &self,
        state: &UiPassState,
        recording: &mut UiRenderPass<'_, '_>,
        target: RecordTarget,
        batches: std::ops::Range<usize>,
    ) -> Result<(), RenderError> {
        if batches.is_empty() {
            return Ok(());
        }
        let pass = &mut *recording.pass;
        let retained = &mut recording.retained;
        let frame = state.prepared.as_ref().expect("prepared draw batches");
        // Isolated attachments are linear, but their glyph coverage must match the root blend.
        let root_blends_in_srgb = state.target_encoding == ColorTransfer::Srgb
            && !frame.signature.target.color_format().is_srgb();
        let globals = Globals {
            view_proj: target.view_proj,
            local_transform: IDENTITY,
            viewport_size: frame.viewport_size,
            attachment_size: target.pixels.size.map(|size| size as f32),
            scale_factor: frame.signature.scale,
            hdr_white_scale: target.white_scale(),
            flags: Globals::encode_flags(
                target.encoding() == 2,
                state.glyph_display_transfer == ColorTransfer::Srgb && !root_blends_in_srgb,
                frame.signature.world_space && !target.is_layer,
                self.gamma.gamma_ratios != [0.0; 4] || self.gamma.contrast != 0.0,
            ),
            primitive_aux_start: state.geometry.instances.extra_start(),
            gamma_ratios: self.gamma.gamma_ratios,
            glyph_contrast: self.gamma.contrast,
            reserved: [0; 3],
        };
        let mut uniforms = None;
        let mut active_transform = None;
        let mut active_pipeline = None;
        let mut active_scissor = recording.scissor;
        let pipelines = &self.pipelines[&target.key];
        let mut index = batches.start;
        while index < batches.end {
            let batch_index = index;
            let batch = &state.geometry.batcher.batches[index];
            let resources = &state.resources[index];
            index = self.next_batch(state, index);
            let mut layer_blend = None;
            if let BatchResources::Layer(id) = *resources {
                let layer = &state.geometry.layers.draws[id];
                if layer.pixels.is_none() {
                    continue;
                }
                // Every layer blend mode contributes the same source-over alpha to coverage.
                if !target.coverage_only && layer.uses_parent_scene() {
                    layer_blend = Some(
                        self.backdrop_pipelines
                            .as_ref()
                            .expect("backdrop pipelines")
                            .scene_layer(target.key),
                    );
                } else if !target.coverage_only && layer.blend_mode != BlendMode::SrcOver {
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
            let scissor = if let Some(rect) = scissor {
                let Some(rect) = target
                    .pixels
                    .scissor(rect)
                    .and_then(|rect| intersect_scissor(rect, recording.scissor))
                else {
                    continue;
                };
                rect
            } else {
                recording.scissor
            };
            if uniforms.is_none() {
                let range = state
                    .uniforms
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .acquire(
                        (&self.device, &frame.queue),
                        (&self.frame_layout, &state.frame_buffers),
                        globals,
                    )?;
                retain(&mut retained.uniforms, Arc::clone(&range.pin));
                uniforms = Some(range);
            }
            if active_scissor != scissor {
                let [x, y, w, h] = scissor;
                pass.set_scissor_rect(x, y, w, h);
                active_scissor = scissor;
            }
            if active_transform != Some(transform) {
                let uniform = uniforms.as_ref().expect("frame uniform range");
                pass.set_bind_group(0, &uniform.binding, &[uniform.offset(transform)]);
                active_transform = Some(transform);
            }
            if active_pipeline != Some(pipeline) {
                match resources {
                    BatchResources::Quad => pass.set_pipeline(&pipelines[0]),
                    BatchResources::Sprite(texture) | BatchResources::External(texture) => {
                        let Some(binding) = texture.current_binding() else {
                            continue;
                        };
                        if let Some(owner) = binding.owner {
                            retain(&mut retained.textures, owner);
                        }
                        pass.set_bind_group(1, &binding.group, &[]);
                        pass.set_pipeline(
                            &pipelines[if matches!(resources, BatchResources::Sprite(_)) {
                                1
                            } else {
                                3
                            }],
                        );
                    }
                    BatchResources::Glyph(binding) => {
                        retain(&mut retained.glyphs, Arc::clone(&state.glyph_pins));
                        pass.set_pipeline(&pipelines[2]);
                        pass.set_bind_group(1, binding, &[]);
                    }
                    BatchResources::Backdrop(index) => {
                        let pipelines = self
                            .backdrop_pipelines
                            .as_ref()
                            .expect("backdrop pipelines");
                        if target.coverage_only {
                            pass.set_pipeline(pipelines.coverage());
                        } else {
                            let blend = pipelines.composite(target.key);
                            pass.set_pipeline(&blend.first);
                            layer_blend = Some(blend);
                            let backdrop = state.backdrop.as_ref().expect("backdrop state");
                            let binding = backdrop.binding(*index);
                            retain(&mut retained.uniforms, Arc::clone(&binding.pin));
                            pass.set_bind_group(1, &binding.group, &[]);
                        }
                    }
                    BatchResources::Layer(id) => {
                        let layer = state.layers.as_ref().expect("layer state").textures[*id]
                            .as_ref()
                            .expect("prepared layer texture");
                        pass.set_pipeline(layer_blend.map_or(&pipelines[3], |blend| &blend.first));
                        let binding = if target.coverage_only {
                            layer
                                .coverage
                                .as_ref()
                                .map_or(&layer.binding, |mask| &mask.binding)
                        } else {
                            &layer.binding
                        };
                        pass.set_bind_group(1, binding, &[]);
                    }
                    BatchResources::Custom(material) => {
                        let material = if !target.is_layer && target.key != frame.signature.target {
                            let backdrop = state.backdrop.as_ref().expect("backdrop prefix");
                            &backdrop.prefix_materials[&batch_index]
                        } else {
                            material
                        };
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
        if active_scissor != recording.scissor {
            let [x, y, w, h] = recording.scissor;
            pass.set_scissor_rect(x, y, w, h);
        }
        Ok(())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use fret_render::{
        AlphaMode, Color, ColorTransfer, DrawList, Icon, IconPath, IconStyle, Rect, TextureId,
        UiSurface, UvRect,
    };

    use super::*;
    use crate::{ExternalTextureDesc, TextureSamplerDesc};

    #[test]
    fn one_completion_fence_releases_all_draws_in_the_native_pass() {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let mut state = renderer.create_pass_state();
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let texture = |usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: 64,
                    height: 64,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let input = texture(wgpu::TextureUsages::TEXTURE_BINDING);
        let output =
            texture(wgpu::TextureUsages::RENDER_ATTACHMENT).create_view(&Default::default());
        let owner = Arc::new(());
        let lease = Arc::downgrade(&owner);
        let id = TextureId(1);
        renderer.register_external_texture(
            id,
            ExternalTextureDesc::from_texture(
                input,
                ColorTransfer::Linear,
                AlphaMode::Straight,
                TextureSamplerDesc::LINEAR,
            )
            .with_owner(owner),
        );
        let bounds = Rect::new(4.0, 4.0, 32.0, 32.0);
        let mut list = DrawList::new();
        list.push_external_texture(bounds, id, UvRect::FULL, Color::WHITE, Default::default());
        list.push_icon(
            &Icon::new([IconPath::new("M2 2H22V22H2Z", IconStyle::Fill)]),
            bounds,
            Color::WHITE,
        );
        renderer
            .prepare(
                &mut state,
                &queue,
                &list,
                PassTargetKey::new(format),
                UiSurface::Offscreen {
                    width: 64.0,
                    height: 64.0,
                    scale_factor: 1.0,
                },
            )
            .unwrap();
        let completed = Arc::new(AtomicUsize::new(0));
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &output,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let mut ui = UiRenderPass::new(&mut pass, [64; 2]);
            ui.completed_fences = Some(completed.clone());
            renderer.render_screen(&state, &mut ui).unwrap();
            let mut projection = ortho_projection(64.0, 64.0);
            projection[3][0] += 0.2;
            renderer
                .render_with_projection(&state, &mut ui, projection)
                .unwrap();
            assert_eq!(ui.retained.uniforms.len(), 2);
            assert_eq!(ui.retained.glyphs.len(), 1);
            assert_eq!(ui.retained.textures.len(), 1);
        }
        assert!(renderer.unregister_external_texture(id));
        drop(state);
        assert_eq!(lease.strong_count(), 1);
        assert_eq!(completed.load(Ordering::Relaxed), 0);
        let submit = queue.submit([encoder.finish()]);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submit),
                timeout: None,
            })
            .unwrap();
        assert_eq!(completed.load(Ordering::Relaxed), 1);
        assert_eq!(lease.strong_count(), 0);
    }
}
