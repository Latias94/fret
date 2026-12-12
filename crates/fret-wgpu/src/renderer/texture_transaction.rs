//! Stage external texture updates atomically without replacing committed views on rollback.

use std::{ops::Deref, sync::Arc};

use fret_render::{DrawList, FontResolver, TextureId, UiSurface};

use super::registry::immediate_texture_validation;
use super::{
    ExternalTextureDesc, FrameStats, InstanceUpload, PassTargetKey, RenderError,
    StagingUploadToken, TextureSlot, UiPassState, WgpuUiRenderer,
};
use crate::batch::BatchBreak;

/// A scoped, atomic texture registry transaction for multi-texture swaps, hot reloads,
/// or producer passes encoded into the same command buffer as the UI.
/// Stage one or more views (synchronously or via [`Self::stage_async`] on WebGPU), then
/// call [`Self::commit`] or [`Self::submitted`] to publish them atomically. Dropping an
/// uncommitted transaction restores prior bindings. Recording a pass that used a
/// rolled-back or superseded candidate returns [`RenderError::InvalidatedTextureCandidate`]
/// until it is prepared again. Discard any encoder with commands recorded against such a candidate.
/// Previously prepared passes keep seeing the committed view while a replacement is staged.
/// Once published, a replacement with the same alpha and transfer modes reaches these passes too.
#[derive(Debug)]
#[must_use = "commit, acknowledge submission, or drop the transaction to roll back"]
pub struct TextureTransaction<'a> {
    renderer: &'a mut WgpuUiRenderer,
    changes: Vec<TextureChange>,
    aborted: bool,
}

const MAX_TEXTURE_CHANGE_SCRATCH_CAP: usize = 64;

#[derive(Debug)]
pub(super) struct TextureChange {
    id: TextureId,
    original: Option<Arc<TextureSlot>>,
    candidate: Option<Arc<TextureSlot>>,
}

impl WgpuUiRenderer {
    /// Opens a scoped texture registry for staging and publishing a batch of changes.
    pub fn texture_transaction(&mut self) -> TextureTransaction<'_> {
        let changes = std::mem::take(&mut self.texture_changes);
        TextureTransaction {
            renderer: self,
            changes,
            aborted: false,
        }
    }
}

impl TextureTransaction<'_> {
    /// Replaces or evicts a view from the scoped registry. A prepare that looks up an evicted
    /// texture returns [`RenderError::MissingTexture`].
    /// Any staging error restores all original entries and aborts the transaction.
    /// Drop the encoder on error. On browser WebGPU, use [`Self::stage_async`].
    pub fn stage(
        &mut self,
        id: TextureId,
        desc: Option<ExternalTextureDesc>,
    ) -> Result<(), RenderError> {
        let result = immediate_texture_validation(self.stage_async(id, desc));
        if matches!(result, Err(RenderError::AsyncTextureValidation)) {
            self.abort();
        }
        result
    }

    /// Stages a candidate after awaiting wgpu validation, including on browser WebGPU.
    /// Canceling the future leaves previously staged changes in the transaction. Drop the
    /// transaction to roll them back.
    pub async fn stage_async(
        &mut self,
        id: TextureId,
        desc: Option<ExternalTextureDesc>,
    ) -> Result<(), RenderError> {
        if self.aborted {
            return Err(RenderError::TextureTransactionAborted);
        }
        let validated = if let Some(desc) = desc {
            match self.renderer.validate_external_texture(id, desc).await {
                Ok(binding) => Some(binding),
                Err(error) => {
                    self.abort();
                    return Err(error);
                }
            }
        } else {
            None
        };
        let original = self.renderer.textures.remove(&id);
        let change = if let Some(change) = self.changes.iter_mut().find(|change| change.id == id) {
            change
        } else {
            self.changes.push(TextureChange {
                id,
                original,
                candidate: None,
            });
            self.changes.last_mut().expect("just staged texture change")
        };
        let previous = change.candidate.take();
        if let Some(candidate) = &previous {
            candidate.invalidate();
        }
        if let Some((flags, binding)) = validated {
            let geometry_revision = change
                .original
                .iter()
                .chain(previous.iter())
                .find(|slot| slot.flags == flags)
                .map_or_else(
                    || self.renderer.next_registration(),
                    |slot| slot.geometry_revision,
                );
            let candidate = Arc::new(TextureSlot::staged(geometry_revision, flags, binding));
            self.renderer.textures.insert(id, Arc::clone(&candidate));
            change.candidate = Some(candidate);
        }
        Ok(())
    }

    /// Atomically publishes all staged texture additions, replacements, and evictions.
    pub fn commit(mut self) -> Result<(), RenderError> {
        if self.aborted {
            return Err(RenderError::TextureTransactionAborted);
        }
        // Defer dropping replaced bindings and old slots until all candidates are published
        // so a panicking caller owner destructor cannot split batch atomicity.
        let mut displaced = Vec::new();
        for change in &self.changes {
            if let Some(candidate) = &change.candidate
                && let Some(old) = candidate.publish(change.original.as_deref())
            {
                displaced.push(old);
            }
        }
        self.changes.clear();
        drop(displaced);
        Ok(())
    }

    /// Publishes the recorded bindings after submitting their producer commands.
    pub fn submitted(self, _submission: &wgpu::SubmissionIndex) -> Result<(), RenderError> {
        self.commit()
    }

    /// Prepares a frame with the staged views available for sampling.
    pub fn prepare(
        &mut self,
        state: &mut UiPassState,
        queue: &wgpu::Queue,
        draw_list: &DrawList,
        target: PassTargetKey,
        surface: UiSurface,
    ) -> Result<FrameStats, RenderError> {
        self.renderer
            .prepare(state, queue, draw_list, target, surface)
    }

    /// Prepares a frame with the staged views and the caller's font resolver.
    pub fn prepare_with_resolver(
        &mut self,
        state: &mut UiPassState,
        queue: &wgpu::Queue,
        draw_list: &DrawList,
        target: PassTargetKey,
        surface: UiSurface,
        fonts: &impl FontResolver,
    ) -> Result<FrameStats, RenderError> {
        self.renderer
            .prepare_with_resolver(state, queue, draw_list, target, surface, fonts)
    }

    /// Prepares a frame with the staged views and reports its draw boundaries.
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

    /// Prepares a frame with the staged views and writes instances to the caller's upload belt.
    pub fn prepare_with_staging<'state>(
        &mut self,
        state: &'state mut UiPassState,
        draw_list: &DrawList,
        target: PassTargetKey,
        surface: UiSurface,
        fonts: &impl FontResolver,
        upload: InstanceUpload<'_>,
    ) -> Result<StagingUploadToken<'state>, RenderError> {
        self.renderer
            .prepare_with_staging(state, draw_list, target, surface, fonts, upload)
    }

    fn abort(&mut self) {
        self.aborted = true;
        self.rollback();
    }

    fn rollback(&mut self) {
        // Complete every candidate invalidation and registry restore before dropping any
        // displaced bindings or slots so panicking owner destructors leave consistent state.
        let mut displaced_bindings = Vec::new();
        let mut displaced_slots = Vec::new();
        for change in &mut self.changes {
            if let Some(candidate) = &change.candidate
                && let Some(old) = candidate.invalidate()
            {
                displaced_bindings.push(old);
            }
            let replaced = if let Some(original) = change.original.take() {
                self.renderer.textures.insert(change.id, original)
            } else {
                self.renderer.textures.remove(&change.id)
            };
            if let Some(slot) = replaced {
                displaced_slots.push(slot);
            }
        }
        self.changes.clear();
        drop(displaced_slots);
        drop(displaced_bindings);
    }
}

impl Deref for TextureTransaction<'_> {
    type Target = WgpuUiRenderer;

    fn deref(&self) -> &Self::Target {
        self.renderer
    }
}

impl Drop for TextureTransaction<'_> {
    fn drop(&mut self) {
        self.rollback();
        if self.changes.is_empty() && self.changes.capacity() <= MAX_TEXTURE_CHANGE_SCRATCH_CAP {
            self.renderer.texture_changes = std::mem::take(&mut self.changes);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use fret_render::{
        AlphaMode, Color, ColorTransfer, Rect, TextureFit, TexturePaint, TextureSampling, UvRect,
    };

    use super::*;
    use crate::renderer::{TextureSamplerDesc, noop_device};

    const TARGET: PassTargetKey = PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
    const SURFACE: UiSurface = UiSurface::Offscreen {
        width: 4.0,
        height: 4.0,
        scale_factor: 1.0,
    };

    fn sampleable_texture(device: &wgpu::Device, label: &str) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
    }

    fn invalid_texture(device: &wgpu::Device) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("invalid-non-sampleable"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
    }

    fn linear_desc(texture: wgpu::Texture) -> ExternalTextureDesc {
        ExternalTextureDesc::from_texture(
            texture,
            ColorTransfer::Linear,
            AlphaMode::Premultiplied,
            TextureSamplerDesc::default(),
        )
    }

    fn renderer_for_prepare() -> (WgpuUiRenderer, wgpu::Device, wgpu::Queue) {
        let (adapter, device, queue) = noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        // The NOOP adapter does not advertise color attachment formats.
        renderer
            .pipelines
            .insert(TARGET, renderer.shaders.pipelines(&device, TARGET));
        (renderer, device, queue)
    }

    fn textured_quad(id: TextureId) -> DrawList {
        let mut list = DrawList::new();
        list.push_external_texture(
            Rect::new(0.0, 0.0, 4.0, 4.0),
            id,
            UvRect::FULL,
            Color::WHITE,
            Default::default(),
        );
        list
    }

    #[test]
    fn noop_validates_builtin_pipelines_and_packs_sampling_for_both_texture_kinds() {
        let (mut renderer, device, queue) = renderer_for_prepare();
        let id = TextureId(1);
        renderer
            .register_external_texture(
                id,
                linear_desc(sampleable_texture(&device, "per-draw sampling")),
            )
            .unwrap();
        let mut state = renderer.create_pass_state();
        let bounds = Rect::new(0.0, 0.0, 4.0, 4.0);
        for sampling in [TextureSampling::Linear, TextureSampling::Nearest] {
            let mut list = DrawList::new();
            let paint = TexturePaint {
                sampling,
                ..TexturePaint::default()
            };
            list.push_fitted_sprite(
                bounds,
                id,
                UvRect::FULL,
                Color::WHITE,
                paint,
                TextureFit::ScaleDown,
            );
            list.push_external_texture_paint(bounds, id, UvRect::FULL, Color::WHITE, paint);
            let stats = renderer
                .prepare(&mut state, &queue, &list, TARGET, SURFACE)
                .unwrap();
            assert_eq!((stats.sprite_instances, stats.external_textures), (1, 1));
            let words = &state.frame_buffers.uploads.instances.words;
            let expected = 1 | ((sampling as u32) << 11);
            assert_eq!(words.len(), 8);
            assert_eq!(words[3][1], expected | (3 << 3));
            assert_eq!(words[7][1], expected);
        }
    }

    #[test]
    fn async_transaction_commits_and_rolls_back_atomically_without_vello() {
        let (adapter, device, _) = noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let id_a = TextureId(11);
        let id_b = TextureId(22);

        renderer
            .register_external_texture(id_a, linear_desc(sampleable_texture(&device, "a-v1")))
            .unwrap();
        let original_revision = renderer.textures[&id_a].geometry_revision;

        // Failed multi-texture reload must roll back earlier staged texture atomically.
        pollster::block_on(async {
            let mut tx = renderer.texture_transaction();
            tx.stage_async(id_a, Some(linear_desc(sampleable_texture(&device, "a-v2"))))
                .await
                .unwrap();
            let err = tx
                .stage_async(id_b, Some(linear_desc(invalid_texture(&device))))
                .await
                .unwrap_err();
            assert!(matches!(err, RenderError::InvalidExternalTexture { id, .. } if id == id_b));
            assert!(matches!(
                tx.commit(),
                Err(RenderError::TextureTransactionAborted)
            ));
        });
        assert_eq!(
            renderer.textures[&id_a].geometry_revision,
            original_revision
        );
        assert!(!renderer.textures.contains_key(&id_b));

        // Dropping an uncommitted transaction rolls back additions and evictions.
        pollster::block_on(async {
            let mut tx = renderer.texture_transaction();
            tx.stage_async(id_a, None).await.unwrap();
            tx.stage_async(id_b, Some(linear_desc(sampleable_texture(&device, "b-v1"))))
                .await
                .unwrap();
        });
        assert_eq!(
            renderer.textures[&id_a].geometry_revision,
            original_revision
        );
        assert!(!renderer.textures.contains_key(&id_b));

        // Successful multi-texture async commit publishes all changes atomically.
        pollster::block_on(async {
            let mut tx = renderer.texture_transaction();
            tx.stage_async(id_a, Some(linear_desc(sampleable_texture(&device, "a-v3"))))
                .await
                .unwrap();
            tx.stage_async(id_b, Some(linear_desc(sampleable_texture(&device, "b-v2"))))
                .await
                .unwrap();
            tx.commit().unwrap();
        });
        assert_eq!(
            renderer.textures[&id_a].geometry_revision,
            original_revision
        );
        assert!(renderer.textures.contains_key(&id_b));
    }

    #[test]
    fn superseded_and_rolled_back_texture_candidates_invalidate_prepared_passes() {
        let (mut renderer, device, queue) = renderer_for_prepare();
        let existing = TextureId(1);
        let added = TextureId(2);
        let existing_draw = textured_quad(existing);
        let added_draw = textured_quad(added);
        let desc = |label| linear_desc(sampleable_texture(&device, label));
        renderer
            .register_external_texture(existing, desc("original"))
            .unwrap();
        let mut original = renderer.create_pass_state();
        renderer
            .prepare(&mut original, &queue, &existing_draw, TARGET, SURFACE)
            .unwrap();
        let mut new_id = renderer.create_pass_state();
        let mut mode_change = renderer.create_pass_state();
        {
            let mut transaction = renderer.texture_transaction();
            transaction
                .stage(added, Some(desc("first candidate")))
                .unwrap();
            transaction
                .prepare(&mut new_id, &queue, &added_draw, TARGET, SURFACE)
                .unwrap();
            transaction.check_recording_state(&new_id).unwrap();

            transaction
                .stage(added, Some(desc("second candidate")))
                .unwrap();
            assert!(matches!(
                transaction.check_recording_state(&new_id),
                Err(RenderError::InvalidatedTextureCandidate)
            ));
            let stats = transaction
                .prepare(&mut new_id, &queue, &added_draw, TARGET, SURFACE)
                .unwrap();
            assert_eq!(stats.instance_upload_bytes, 0);
            transaction.check_recording_state(&new_id).unwrap();
            transaction
                .stage(
                    existing,
                    Some(desc("new mode").with(|desc| desc.alpha = AlphaMode::Straight)),
                )
                .unwrap();
            transaction
                .prepare(&mut mode_change, &queue, &existing_draw, TARGET, SURFACE)
                .unwrap();
            transaction.check_recording_state(&mode_change).unwrap();
            transaction.check_recording_state(&original).unwrap();
        }

        let mut encoder = device.create_command_encoder(&Default::default());
        for state in [&mut new_id, &mut mode_change] {
            assert!(matches!(
                renderer.prepare_layers(
                    state,
                    &mut encoder,
                    [4; 2],
                    super::super::BackdropSource::Clear(wgpu::Color::BLACK)
                ),
                Err(RenderError::InvalidatedTextureCandidate)
            ));
        }
        renderer.check_recording_state(&original).unwrap();
        assert_eq!(
            renderer
                .prepare(&mut original, &queue, &existing_draw, TARGET, SURFACE)
                .unwrap()
                .instance_upload_bytes,
            0
        );
        assert!(
            renderer
                .prepare(&mut mode_change, &queue, &existing_draw, TARGET, SURFACE)
                .unwrap()
                .instance_upload_bytes
                > 0
        );
        renderer.check_recording_state(&mode_change).unwrap();
    }

    #[test]
    fn same_mode_candidates_reuse_geometry_and_keep_bindings_isolated_until_commit() {
        let (mut renderer, device, queue) = renderer_for_prepare();
        let id = TextureId(1);
        let list = textured_quad(id);
        let desc = |label| linear_desc(sampleable_texture(&device, label));
        renderer
            .register_external_texture(id, desc("original"))
            .unwrap();
        let mut original = renderer.create_pass_state();
        let mut candidate = renderer.create_pass_state();
        let mut absent = renderer.create_pass_state();
        renderer
            .prepare(&mut original, &queue, &list, TARGET, SURFACE)
            .unwrap();
        renderer
            .prepare(&mut candidate, &queue, &list, TARGET, SURFACE)
            .unwrap();
        let binding = |state: &UiPassState| {
            state.revisions.textures[&id]
                .binding
                .as_ref()
                .unwrap()
                .current_binding()
                .unwrap()
                .group
        };
        let committed = binding(&original);
        assert_eq!(binding(&candidate), committed);
        {
            let mut transaction = renderer.texture_transaction();
            transaction.stage(id, Some(desc("staged"))).unwrap();
            assert_eq!(
                transaction
                    .prepare(&mut candidate, &queue, &list, TARGET, SURFACE)
                    .unwrap()
                    .instance_upload_bytes,
                0
            );
            assert_eq!(binding(&original), committed);
            assert_ne!(binding(&candidate), committed);
            transaction.stage(id, None).unwrap();
            assert!(matches!(
                transaction.check_recording_state(&candidate),
                Err(RenderError::InvalidatedTextureCandidate)
            ));
            assert!(
                matches!(transaction.prepare(&mut absent, &queue, &list, TARGET, SURFACE), Err(RenderError::MissingTexture(missing)) if missing == id)
            );
            transaction
                .prepare(&mut absent, &queue, &DrawList::new(), TARGET, SURFACE)
                .unwrap();
            transaction.check_recording_state(&original).unwrap();
        }

        assert!(matches!(
            renderer.check_recording_state(&candidate),
            Err(RenderError::InvalidatedTextureCandidate)
        ));
        renderer.check_recording_state(&original).unwrap();
        renderer.check_recording_state(&absent).unwrap();
        assert_eq!(
            renderer
                .prepare(&mut candidate, &queue, &list, TARGET, SURFACE)
                .unwrap()
                .instance_upload_bytes,
            0
        );
        renderer.check_recording_state(&candidate).unwrap();
        assert_eq!(binding(&candidate), committed);

        let mut transaction = renderer.texture_transaction();
        transaction.stage(id, Some(desc("published"))).unwrap();
        assert_eq!(
            transaction
                .prepare(&mut candidate, &queue, &list, TARGET, SURFACE)
                .unwrap()
                .instance_upload_bytes,
            0
        );
        let published = binding(&candidate);
        assert_eq!(binding(&original), committed);
        assert_ne!(published, committed);
        transaction.commit().unwrap();
        assert_eq!(binding(&original), published);
        assert_eq!(binding(&candidate), published);
    }
}
