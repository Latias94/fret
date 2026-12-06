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
/// uncommitted transaction rolls back all staged changes and restores prior bindings.
#[derive(Debug)]
#[must_use = "commit, acknowledge submission, or drop the transaction to roll back"]
pub struct TextureTransaction<'a> {
    renderer: &'a mut WgpuUiRenderer,
    changes: Vec<TextureChange>,
    aborted: bool,
}

#[derive(Debug)]
struct TextureChange {
    id: TextureId,
    original: Option<Arc<TextureSlot>>,
    candidate: Option<Arc<TextureSlot>>,
}

impl WgpuUiRenderer {
    pub fn texture_transaction(&mut self) -> TextureTransaction<'_> {
        TextureTransaction {
            renderer: self,
            changes: Vec::new(),
            aborted: false,
        }
    }
}

impl TextureTransaction<'_> {
    /// Replaces or evicts a candidate view from the scoped registry.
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
            if let Some(candidate) = change.candidate.take() {
                candidate.finish_staging(false);
            }
            change
        } else {
            self.changes.push(TextureChange {
                id,
                original,
                candidate: None,
            });
            self.changes.last_mut().expect("just staged texture change")
        };
        if let Some((flags, binding)) = validated {
            let revision = self.renderer.next_registration();
            let candidate = Arc::new(TextureSlot::staged(
                revision,
                flags,
                binding,
                change.original.as_deref(),
            ));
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
        for change in self.changes.drain(..) {
            if let Some(candidate) = change.candidate {
                candidate.finish_staging(true);
            }
        }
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
        for change in self.changes.drain(..) {
            if let Some(candidate) = change.candidate {
                candidate.finish_staging(false);
            }
            if let Some(original) = change.original {
                self.renderer.textures.insert(change.id, original);
            } else {
                self.renderer.textures.remove(&change.id);
            }
        }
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
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use fret_render::{AlphaMode, ColorTransfer};

    use super::*;
    use crate::renderer::{TextureSamplerDesc, noop_device};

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

    #[test]
    fn async_transaction_commits_and_rolls_back_atomically_without_vello() {
        let (adapter, device, _) = noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let id_a = TextureId(11);
        let id_b = TextureId(22);

        renderer
            .register_external_texture(id_a, linear_desc(sampleable_texture(&device, "a-v1")))
            .unwrap();
        let rev_a1 = renderer.textures[&id_a].revision;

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
        assert_eq!(renderer.textures[&id_a].revision, rev_a1);
        assert!(!renderer.textures.contains_key(&id_b));

        // Dropping an uncommitted transaction rolls back additions and evictions.
        pollster::block_on(async {
            let mut tx = renderer.texture_transaction();
            tx.stage_async(id_a, None).await.unwrap();
            tx.stage_async(id_b, Some(linear_desc(sampleable_texture(&device, "b-v1"))))
                .await
                .unwrap();
        });
        assert_eq!(renderer.textures[&id_a].revision, rev_a1);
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
        assert!(renderer.textures[&id_a].revision > rev_a1);
        assert!(renderer.textures.contains_key(&id_b));
    }
}
