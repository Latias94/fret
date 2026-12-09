//! Revision-tracked registrations for textures, samplers, and custom materials.

use std::{
    future::Future,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll, Waker},
};

use fret_render::{ColorTransfer, MaterialId, TextureId};
use wgpu::{ErrorFilter, TextureDimension, TextureFormat, TextureUsages};

use super::resources::{TextureBinding, texture_binding};
use super::{
    ExternalTextureDesc, Material, MaterialDesc, PassTargetKey, RenderError, TextureSlot,
    WgpuUiRenderer,
};

impl WgpuUiRenderer {
    /// Registers or replaces a filterable 2D view for a viewport or sprite atlas.
    /// Supply resources created on this renderer's device and wgpu instance.
    /// A rejected replacement preserves the published binding and lease. On browser WebGPU,
    /// use [`Self::register_external_texture_async`] to wait for validation.
    pub fn register_external_texture(
        &mut self,
        id: TextureId,
        desc: ExternalTextureDesc,
    ) -> Result<(), RenderError> {
        immediate_texture_validation(self.register_external_texture_async(id, desc))
    }

    /// Registers a view after awaiting wgpu validation, including on browser WebGPU.
    pub async fn register_external_texture_async(
        &mut self,
        id: TextureId,
        desc: ExternalTextureDesc,
    ) -> Result<(), RenderError> {
        let (flags, binding) = self.validate_external_texture(id, desc).await?;
        if let Some(slot) = self.textures.get(&id).filter(|slot| slot.flags == flags) {
            slot.replace_binding(binding);
        } else {
            let geometry_revision = self.next_registration();
            self.textures.insert(
                id,
                Arc::new(TextureSlot::new(geometry_revision, flags, binding)),
            );
        }
        Ok(())
    }

    pub(super) async fn validate_external_texture(
        &mut self,
        id: TextureId,
        desc: ExternalTextureDesc,
    ) -> Result<(u32, TextureBinding), RenderError> {
        let texture = desc.texture();
        check_texture_properties(
            texture.dimension(),
            texture.sample_count(),
            texture.usage(),
            desc.view_format(),
            desc.transfer,
        )
        .map_err(|reason| RenderError::InvalidExternalTexture { id, reason })?;

        // The backing texture and deferred descriptor identify the intended view. Keep both
        // creation and binding within the scopes so either can fail before publication.
        let memory = self.device.push_error_scope(ErrorFilter::OutOfMemory);
        let internal = self.device.push_error_scope(ErrorFilter::Internal);
        let validation = self.device.push_error_scope(ErrorFilter::Validation);
        let sampler_desc = desc
            .sampler
            .normalized(self.capabilities.anisotropic_filtering);
        let sampler = self
            .samplers
            .get(&sampler_desc)
            .cloned()
            .unwrap_or_else(|| sampler_desc.create(&self.device));
        let group = texture_binding(
            &self.device,
            &self.textures_layout,
            &sampler,
            &desc.resolve_view(),
        );
        // Pop every scope before yielding. A pending validation must leave the caller's
        // error stack intact even when the future is canceled.
        let validation = validation.pop();
        let internal = internal.pop();
        let memory = memory.pop();
        if let Some(error) = validation.await.or(internal.await).or(memory.await) {
            return Err(RenderError::ExternalTextureBinding { id, error });
        }
        self.samplers.entry(sampler_desc).or_insert(sampler);
        Ok((
            desc.sample_flags(),
            TextureBinding {
                group,
                owner: desc.owner,
            },
        ))
    }

    /// Replaces a registered view. A view or sampler update reaches prepared states that share
    /// the current registration. Changing transfer or alpha starts a new binding for future
    /// prepares because those modes are part of the instance data. Returns `Ok(false)` if the
    /// texture is absent. On browser WebGPU, use [`Self::update_external_texture_async`].
    pub fn update_external_texture(
        &mut self,
        id: TextureId,
        desc: ExternalTextureDesc,
    ) -> Result<bool, RenderError> {
        immediate_texture_validation(self.update_external_texture_async(id, desc))
    }

    /// Replaces a registered view after awaiting wgpu validation, including on browser WebGPU.
    pub async fn update_external_texture_async(
        &mut self,
        id: TextureId,
        desc: ExternalTextureDesc,
    ) -> Result<bool, RenderError> {
        if !self.textures.contains_key(&id) {
            return Ok(false);
        }
        self.register_external_texture_async(id, desc).await?;
        Ok(true)
    }

    /// Signals an in-place texture write so the next prepare can refresh cached composites.
    /// The registration, view and prepared instances keep their current bindings.
    pub fn mark_texture_updated(&self, id: TextureId) -> bool {
        self.textures.get(&id).is_some_and(|slot| {
            slot.mark_updated();
            true
        })
    }

    /// Removes the registry entry. Previously prepared states may still draw it.
    #[must_use]
    pub fn unregister_external_texture(&mut self, id: TextureId) -> bool {
        self.textures.remove(&id).is_some()
    }

    /// Returns the number of texture IDs in this renderer's registry.
    pub fn external_texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Returns Fret's group 0 layout for globals, instances, and clip chains.
    /// [`fret_render::QUAD_SHADER_PRELUDE`] provides the WGSL ABI.
    pub fn material_layout(&self) -> &wgpu::BindGroupLayout {
        &self.frame_layout
    }

    /// Looks up the stable ID assigned to a material name by this renderer.
    pub fn material_id(&self, name: &str) -> Option<MaterialId> {
        self.material_names.get(name).copied()
    }

    /// Registers a custom pipeline for a name such as `@pkg/name` and one pass target.
    /// The same name returns the same ID across targets and pipeline replacements.
    /// ID zero is reserved for pending materials and is never returned.
    pub fn register_material(&mut self, name: &str, desc: MaterialDesc<'_>) -> MaterialId {
        let id = if let Some(&id) = self.material_names.get(name) {
            id
        } else {
            let id = MaterialId(self.next_material_id);
            self.next_material_id = self
                .next_material_id
                .checked_add(1)
                .expect("material IDs exhausted");
            self.material_names.insert(name.into(), id);
            id
        };
        let key = (id, desc.target);
        let extra_layouts = desc.extra_layouts.map(|layout| layout.cloned());
        let mut extra_groups = [None, None, None];
        if let Some(material) = self.materials.get(&key) {
            let old = material
                .extra_groups
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for index in 0..extra_groups.len() {
                if extra_layouts[index] == material.extra_layouts[index] {
                    extra_groups[index] = old[index].clone();
                }
            }
        }
        let revision = self.next_registration();
        self.materials.insert(
            key,
            Arc::new(Material {
                revision,
                pipeline: desc.pipeline,
                shader_clipped: desc.shader_clipped,
                batchable: desc.batchable,
                extra_layouts,
                extra_groups: Mutex::new(extra_groups),
            }),
        );
        id
    }

    /// Sets a binding at a registered material group in `1..=3`.
    #[must_use]
    pub fn set_material_bind_group(
        &mut self,
        id: MaterialId,
        target: PassTargetKey,
        group: u32,
        bind_group: wgpu::BindGroup,
    ) -> bool {
        let Some(index) = group
            .checked_sub(1)
            .filter(|&index| index < 3)
            .map(|i| i as usize)
        else {
            return false;
        };
        let Some(material) = self
            .materials
            .get(&(id, target))
            .filter(|m| m.extra_layouts[index].is_some())
        else {
            return false;
        };
        material
            .extra_groups
            .lock()
            .unwrap_or_else(PoisonError::into_inner)[index] = Some(bind_group);
        true
    }

    /// Removes all target pipelines for a material ID. Returns whether the ID was registered.
    #[must_use]
    pub fn unregister_material(&mut self, id: MaterialId) -> bool {
        let count = self.materials.len();
        self.materials
            .retain(|(registered, _), _| *registered != id);
        let removed = self.materials.len() != count;
        if removed {
            self.material_names
                .retain(|_, registered| *registered != id);
        }
        removed
    }

    /// Removes attachment-specific built-in pipelines lacking a prepared pass.
    /// Recorded commands retain their pipelines independently in wgpu.
    pub fn prune_unused_pipelines(&mut self) -> usize {
        let prior = self.pipelines.len();
        self.pipeline_owners
            .retain(|_, pin| Arc::strong_count(pin) > 1);
        self.pipelines
            .retain(|key, _| self.pipeline_owners.contains_key(key));
        self.layer_pipelines
            .retain(|(key, _, _), _| self.pipeline_owners.contains_key(key));
        if let Some(backdrop) = &mut self.backdrop_pipelines {
            backdrop.retain_targets(|key| self.pipeline_owners.contains_key(key));
        }
        prior - self.pipelines.len()
    }

    pub(super) fn next_registration(&mut self) -> u64 {
        self.registration_serial = self
            .registration_serial
            .checked_add(1)
            .expect("resource revisions exhausted");
        self.registration_serial
    }
}

pub(super) fn immediate_texture_validation<T>(
    operation: impl Future<Output = Result<T, RenderError>>,
) -> Result<T, RenderError> {
    match std::pin::pin!(operation).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(result) => result,
        Poll::Pending => Err(RenderError::AsyncTextureValidation),
    }
}

fn check_texture_properties(
    dimension: TextureDimension,
    samples: u32,
    usage: TextureUsages,
    view_format: Option<TextureFormat>,
    transfer: ColorTransfer,
) -> Result<(), &'static str> {
    if dimension != TextureDimension::D2 || samples != 1 {
        return Err("use a single-sample 2D backing texture");
    }
    if !usage.contains(TextureUsages::TEXTURE_BINDING) {
        return Err("create the backing texture with TEXTURE_BINDING usage");
    }
    if transfer == ColorTransfer::Srgb {
        let Some(format) = view_format else {
            return Err(
                "use ExternalTextureDesc::from_texture or from_texture_view to declare sRGB samples",
            );
        };
        if format.is_srgb() {
            return Err("sRGB views already decode their samples. Use ColorTransfer::Linear");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_texture_requires_a_single_sample_2d_sampleable_backing() {
        let check = |dimension, samples, usage| {
            check_texture_properties(dimension, samples, usage, None, ColorTransfer::Linear)
        };
        let sampled = TextureUsages::TEXTURE_BINDING;
        assert!(check(TextureDimension::D2, 1, sampled).is_ok());
        assert!(check(TextureDimension::D3, 1, sampled).is_err());
        assert!(check(TextureDimension::D2, 4, sampled).is_err());
        assert!(check(TextureDimension::D2, 1, TextureUsages::RENDER_ATTACHMENT).is_err());
    }

    #[test]
    fn encoded_samples_require_a_known_nonlinear_input_to_the_shader() {
        let check = |format, transfer| {
            check_texture_properties(
                TextureDimension::D2,
                1,
                TextureUsages::TEXTURE_BINDING,
                format,
                transfer,
            )
        };
        let unorm = Some(TextureFormat::Rgba8Unorm);
        let srgb = Some(TextureFormat::Rgba8UnormSrgb);
        assert!(check(unorm, ColorTransfer::Srgb).is_ok());
        assert!(check(srgb, ColorTransfer::Srgb).is_err());
        assert!(check(None, ColorTransfer::Srgb).is_err());
        assert!(check(srgb, ColorTransfer::Linear).is_ok());
        assert!(check(None, ColorTransfer::Linear).is_ok());
    }
}
