//! Stage render-target producers without replacing the committed view on an abandoned frame.

use std::{ops::Deref, sync::Arc};

use fret_render::{DrawList, FontResolver, TextureId, UiSurface};

use super::registry::immediate_texture_validation;
use super::{
    ExternalTextureDesc, FrameStats, InstanceUpload, PassTargetKey, RenderError,
    StagingUploadToken, TextureSlot, UiPassState, WgpuUiRenderer,
};
use crate::batch::BatchBreak;

/// A scoped texture registry for producers encoded into the same command buffer as the UI.
/// Record with this registry and acknowledge successful submission to publish replacements.
/// Drop both the transaction and its command buffer to abandon a frame.
#[derive(Debug)]
#[must_use = "acknowledge submission or drop the unsubmitted encoder with the texture transaction"]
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

    /// Publishes the recorded bindings after submitting their producer commands.
    pub fn submitted(mut self, _submission: &wgpu::SubmissionIndex) -> Result<(), RenderError> {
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
