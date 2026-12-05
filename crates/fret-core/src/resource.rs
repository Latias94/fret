//! Caller-resolved paint resources.

use std::sync::{Arc, Weak};

use fret_render::{Color, MaterialId, TextureId};

use crate::{DirtyFlags, NodeId, NodeKind, TreeError, UiTree};

/// A retained paint grant that expires when its owner drops the registration.
#[derive(Debug, Clone)]
pub struct MaterialPaintLease {
    id: MaterialId,
    registration: Weak<()>,
    invalidated: bool,
}

impl MaterialPaintLease {
    pub fn new(id: MaterialId, registration: &Arc<()>) -> Self {
        Self {
            id,
            registration: Arc::downgrade(registration),
            invalidated: false,
        }
    }

    pub fn permits(&self, id: MaterialId) -> bool {
        self.id == id && self.registration.strong_count() != 0
    }
}

impl PartialEq for MaterialPaintLease {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.registration.ptr_eq(&other.registration)
    }
}

impl Eq for MaterialPaintLease {}

/// The resolution status of a declared resource, independent of its fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceStatus {
    Loading,
    Ready,
    Error,
}

/// The caller's current result for a texture resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureResolution {
    Loading,
    /// A texture handle already registered by the caller. Zero is an error.
    Ready(TextureId),
    Error,
}

impl TextureResolution {
    pub const fn status(self) -> ResourceStatus {
        match self {
            Self::Loading => ResourceStatus::Loading,
            Self::Ready(texture) if texture.0 != 0 => ResourceStatus::Ready,
            Self::Ready(_) | Self::Error => ResourceStatus::Error,
        }
    }
}

/// Optional resource resolution and fallback for a sprite or viewport.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct TextureResource {
    /// `None` leaves the primitive's ordinary texture binding in control.
    pub resolution: Option<TextureResolution>,
    pub fallback_texture: Option<TextureId>,
    pub fallback_color: Option<Color>,
}

impl TextureResource {
    pub fn status(&self) -> Option<ResourceStatus> {
        self.resolution.map(TextureResolution::status)
    }

    /// Selects the resolved or directly bound texture, then the fallback texture.
    pub fn effective_texture(&self, direct: Option<TextureId>) -> Option<TextureId> {
        let primary = match self.resolution {
            None => direct,
            Some(TextureResolution::Ready(texture)) => Some(texture),
            Some(TextureResolution::Loading | TextureResolution::Error) => None,
        };
        primary
            .filter(|texture| texture.0 != 0)
            .or_else(|| self.fallback_texture.filter(|texture| texture.0 != 0))
    }

    /// Selects the color placeholder only when no texture is usable.
    pub fn fallback_color(&self, direct: Option<TextureId>) -> Option<Color> {
        if self.effective_texture(direct).is_none() {
            self.fallback_color
        } else {
            None
        }
    }
}

impl UiTree {
    /// Invalidates cached paint when the host registry changes. The rejected
    /// lease stays attached so its node cannot fall back to an unmanaged ID.
    pub fn invalidate_revoked_material_paint(&mut self) {
        let mut revoked = smallvec::SmallVec::<[NodeId; 8]>::new();
        for (node, lease) in &mut self.material_paint_leases {
            if !lease.invalidated && !lease.permits(lease.id) {
                lease.invalidated = true;
                revoked.push(node);
            }
        }
        for node in revoked {
            self.mark_dirty(node, DirtyFlags::PAINT);
        }
    }

    /// Pins a registry-managed custom draw to the current host registration.
    pub fn set_material_paint_lease(
        &mut self,
        node: NodeId,
        lease: Option<MaterialPaintLease>,
    ) -> Result<bool, TreeError> {
        self.kind(node).ok_or(TreeError::MissingNode)?;
        let changed = crate::tree::update_sparse(&mut self.material_paint_leases, node, lease);
        if changed {
            self.mark_dirty(node, DirtyFlags::PAINT);
        }
        Ok(changed)
    }

    /// Updates a sprite or viewport. An empty value removes its sparse state.
    pub fn set_texture_resource(
        &mut self,
        id: NodeId,
        resource: TextureResource,
    ) -> Result<bool, TreeError> {
        if !matches!(
            self.kind(id).ok_or(TreeError::MissingNode)?,
            NodeKind::Sprite { .. } | NodeKind::Viewport { .. }
        ) {
            return Ok(false);
        }
        let changed = if resource == TextureResource::default() {
            self.texture_resources.remove(id).is_some()
        } else if self.texture_resources.get(id) != Some(&resource) {
            self.texture_resources.insert(id, resource);
            true
        } else {
            false
        };
        if changed {
            self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::HIT);
        }
        Ok(changed)
    }

    pub fn texture_resource(&self, id: NodeId) -> Option<&TextureResource> {
        self.texture_resources.get(id)
    }

    pub fn resource_status(&self, id: NodeId) -> Option<ResourceStatus> {
        self.texture_resource(id)?.status()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_resolution_and_fallback_are_independent() {
        let direct = Some(TextureId(1));
        let fallback = TextureId(2);
        let ready = TextureId(3);
        let mut resource = TextureResource {
            resolution: None,
            fallback_texture: Some(fallback),
            fallback_color: Some(Color::WHITE),
        };
        assert_eq!(resource.status(), None);
        assert_eq!(resource.effective_texture(direct), direct);

        resource.resolution = Some(TextureResolution::Loading);
        assert_eq!(resource.status(), Some(ResourceStatus::Loading));
        assert_eq!(resource.effective_texture(direct), Some(fallback));
        assert_eq!(resource.fallback_color(direct), None);

        resource.resolution = Some(TextureResolution::Ready(ready));
        assert_eq!(resource.status(), Some(ResourceStatus::Ready));
        assert_eq!(resource.effective_texture(direct), Some(ready));

        resource.resolution = Some(TextureResolution::Error);
        assert_eq!(resource.status(), Some(ResourceStatus::Error));
        assert_eq!(resource.effective_texture(direct), Some(fallback));
        resource.fallback_texture = Some(TextureId(0));
        assert_eq!(resource.effective_texture(direct), None);
        assert_eq!(resource.fallback_color(direct), Some(Color::WHITE));

        resource.resolution = Some(TextureResolution::Ready(TextureId(0)));
        assert_eq!(resource.status(), Some(ResourceStatus::Error));
        assert_eq!(resource.fallback_color(direct), Some(Color::WHITE));
    }
}
