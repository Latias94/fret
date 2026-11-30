//! Stage render-target producers without replacing the committed view on an abandoned frame.

use std::{
    ops::{Deref, DerefMut},
    sync::Arc,
};

use fret_render::TextureId;

use super::{ExternalTextureDesc, TextureSlot, WgpuUiRenderer};

/// A scoped texture registry for producers encoded into the same command buffer as the UI.
/// Record with this registry and acknowledge successful submission to publish replacements.
/// Drop both the transaction and its command buffer to abandon a frame.
#[derive(Debug)]
#[must_use = "acknowledge submission or drop the unsubmitted encoder with the texture transaction"]
pub struct TextureTransaction<'a> {
    renderer: &'a mut WgpuUiRenderer,
    changes: Vec<TextureChange>,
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
        }
    }
}

impl TextureTransaction<'_> {
    /// Replaces or evicts a candidate view from the scoped registry.
    pub fn stage(&mut self, id: TextureId, desc: Option<ExternalTextureDesc>) {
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
        if let Some(desc) = desc {
            let flags = desc.sample_flags();
            let binding = self.renderer.create_texture_binding(desc);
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
    }

    /// Publishes the recorded bindings after submitting their producer commands.
    pub fn submitted(mut self, _submission: &wgpu::SubmissionIndex) {
        for change in self.changes.drain(..) {
            if let Some(candidate) = change.candidate {
                let current = self.renderer.textures.get(&change.id);
                candidate.finish_staging(current.is_some_and(|slot| Arc::ptr_eq(slot, &candidate)));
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

impl DerefMut for TextureTransaction<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.renderer
    }
}

impl Drop for TextureTransaction<'_> {
    fn drop(&mut self) {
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
