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
        let sampler = self
            .samplers
            .entry(desc.sampler)
            .or_insert_with(|| desc.sampler.create(&self.device));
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

    /// Returns the globals and instance layouts used by custom material pipelines.
    /// Both layouts use binding zero. [`fret_render::QUAD_SHADER_PRELUDE`] provides the WGSL ABI.
    pub fn material_layouts(&self) -> [&wgpu::BindGroupLayout; 2] {
        [&self.uniform_layout, &self.instance_layout]
    }

    /// Looks up the stable ID assigned to a material name by this renderer.
    pub fn material_id(&self, name: &str) -> Option<MaterialId> {
        self.material_names.get(name).copied()
    }

    /// Registers a custom pipeline for a name such as `@pkg/name` and one pass target.
    /// The same name returns the same ID across targets and pipeline replacements.
    pub fn register_material(&mut self, name: &str, desc: MaterialDesc<'_>) -> MaterialId {
        let id = if let Some(&id) = self.material_names.get(name) {
            id
        } else {
            let id = MaterialId(self.material_names.len() as u32);
            self.material_names.insert(name.into(), id);
            id
        };
        let key = (id, desc.target);
        let extra_layout = desc.extra_layout.cloned();
        let extra_group = self
            .materials
            .get(&key)
            .filter(|material| material.extra_layout == extra_layout)
            .and_then(|material| {
                material
                    .extra_group
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            });
        let revision = self.next_registration();
        self.materials.insert(
            key,
            Arc::new(Material {
                revision,
                pipeline: desc.pipeline,
                shader_clipped: desc.shader_clipped,
                batchable: desc.batchable,
                extra_layout,
                extra_group: Mutex::new(extra_group),
            }),
        );
        id
    }

    /// Sets the group 2 binding for a material target whose descriptor supplied an extra layout.
    #[must_use]
    pub fn set_material_bind_group(
        &mut self,
        id: MaterialId,
        target: PassTargetKey,
        bind_group: wgpu::BindGroup,
    ) -> bool {
        let Some(material) = self
            .materials
            .get(&(id, target))
            .filter(|m| m.extra_layout.is_some())
        else {
            return false;
        };
        *material
            .extra_group
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(bind_group);
        true
    }

    #[must_use]
    pub fn unregister_material(&mut self, id: MaterialId) -> bool {
        let count = self.materials.len();
        self.materials
            .retain(|(registered, _), _| *registered != id);
        self.materials.len() != count
    }

    pub(super) fn next_registration(&mut self) -> u64 {
        self.registration_serial = self
            .registration_serial
            .checked_add(1)
            .expect("resource revisions exhausted");
        self.registration_serial
    }
}
