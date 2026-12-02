//! Revision-tracked registrations for textures, samplers, and custom materials.

use std::sync::{Arc, Mutex, PoisonError};

use fret_render::{MaterialId, TextureId};

use super::resources::{TextureBinding, texture_binding};
use super::{
    ExternalTextureDesc, Material, MaterialDesc, PassTargetKey, TextureSlot, WgpuUiRenderer,
};

impl WgpuUiRenderer {
    /// Registers or replaces a filterable 2D view for a viewport or sprite atlas.
    pub fn register_external_texture(&mut self, id: TextureId, desc: ExternalTextureDesc) {
        let flags = desc.sample_flags();
        let binding = self.create_texture_binding(desc);
        if let Some(slot) = self.textures.get(&id).filter(|slot| slot.flags == flags) {
            slot.replace_binding(binding);
        } else {
            let revision = self.next_registration();
            self.textures
                .insert(id, Arc::new(TextureSlot::new(revision, flags, binding)));
        }
    }

    pub(super) fn create_texture_binding(&mut self, desc: ExternalTextureDesc) -> TextureBinding {
        let sampler = desc
            .sampler
            .normalized(self.capabilities.anisotropic_filtering);
        let sampler = self
            .samplers
            .entry(sampler)
            .or_insert_with(|| sampler.create(&self.device));
        TextureBinding {
            group: texture_binding(&self.device, &self.textures_layout, sampler, &desc.view),
            owner: desc.owner,
        }
    }

    /// Replaces a registered view. A view or sampler update reaches prepared states that share
    /// the current registration. Changing transfer or alpha starts a new binding for future
    /// prepares because those modes are part of the instance data.
    #[must_use]
    pub fn update_external_texture(&mut self, id: TextureId, desc: ExternalTextureDesc) -> bool {
        if !self.textures.contains_key(&id) {
            return false;
        }
        self.register_external_texture(id, desc);
        true
    }

    /// Removes the registry entry. Previously prepared states may still draw it.
    #[must_use]
    pub fn unregister_external_texture(&mut self, id: TextureId) -> bool {
        self.textures.remove(&id).is_some()
    }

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
