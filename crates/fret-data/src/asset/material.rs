//! Host registrations for custom material bindings.
//!
//! Publish each renderer registration and its reflected layout through the owning
//! [`DataStore`](crate::DataStore). Bind the authored material to the source passed to
//! [`DataStore::set_registered_material`](crate::DataStore::set_registered_material).
//! A host that queues extracted draws pairs them with the registry revision and discards
//! stale draws before submitting them to a renderer that can reuse material IDs.

use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use fret_core::MaterialPaintLease;
use fret_render::MaterialId;
use thiserror::Error;

use crate::schema::{DescriptorError, TagSpec, UniformDescriptor, validate_descriptor};

/// The fingerprint of the semantic fields and byte layout of a reflected material block.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MaterialLayoutDigest(Arc<str>);

impl MaterialLayoutDigest {
    /// Validates reflection and fingerprints the physical layout. Authoring defaults and
    /// requiredness belong to the tag descriptor, while reflection order is immaterial.
    pub fn from_uniforms(uniforms: &[UniformDescriptor]) -> Result<Self, DescriptorError> {
        let mut layout =
            TagSpec::new("material_layout", &[]).descriptor("fret", 1, "material_layout");
        layout.properties.clear();
        layout.forward_groups.clear();
        layout.material_uniforms.extend_from_slice(uniforms);
        validate_descriptor(&layout)?;
        for uniform in &mut layout.material_uniforms {
            uniform.default = None;
            uniform.required = false;
        }
        layout
            .material_uniforms
            .sort_unstable_by_key(|uniform| uniform.offset);
        Ok(Self(layout.digest().into()))
    }

    /// Returns the canonical material registration key.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Identifies one registration, including across registry or renderer replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MaterialGeneration(u64);

/// Proof that a generation matched the expected reflection layout at admission.
/// Check `MaterialRegistry::accepts` before publishing or using a retained lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaterialLease {
    id: MaterialId,
    generation: MaterialGeneration,
}

impl MaterialLease {
    /// Returns the renderer handle associated with this lease.
    pub fn id(self) -> MaterialId {
        self.id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Availability of a host-registered material.
pub enum MaterialResolution {
    /// The material is known but has no live renderer lease yet.
    Pending,
    /// The material is registered and available for rendering.
    Ready(MaterialLease),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
/// An operation violated the material registry contract.
pub enum MaterialRegistryError {
    #[error("material zero is reserved for pending resources")]
    /// The renderer handle is reserved for the built-in material.
    ReservedId,
    #[error("material registration generations exhausted")]
    /// The material generation counter has reached its limit.
    GenerationExhausted,
    #[error("material ID is unregistered")]
    /// The registry has no active entry for this material.
    Unregistered,
    #[error("material registration generation is missing or stale")]
    /// The supplied lease belongs to a previous registration.
    GenerationMismatch,
    #[error("material reflection layout does not match the authored layout")]
    /// The supplied layout differs from the registered layout.
    LayoutMismatch,
    #[error("material source is not a compatible host path")]
    /// The source referent violates the material registry contract.
    InvalidSource,
}

#[derive(Debug)]
struct Registration {
    generation: MaterialGeneration,
    layout: MaterialLayoutDigest,
    paint_owner: Arc<()>,
}

/// Owns live material registrations. Replacing or retiring a registration revokes all of
/// its leases in the same mutation. Hosts pair registry mutations with resource publication.
#[derive(Debug, Default)]
pub struct MaterialRegistry {
    entries: HashMap<MaterialId, Registration>,
    revision: u64,
}

impl MaterialRegistry {
    /// Publishes a new generation for a live renderer ID and invalidates any prior generation.
    pub fn register(
        &mut self,
        id: MaterialId,
        layout: MaterialLayoutDigest,
    ) -> Result<MaterialGeneration, MaterialRegistryError> {
        if id == MaterialId(0) {
            return Err(MaterialRegistryError::ReservedId);
        }
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
        let mut current = NEXT_GENERATION.load(Ordering::Relaxed);
        let generation = loop {
            let next = current
                .checked_add(1)
                .ok_or(MaterialRegistryError::GenerationExhausted)?;
            match NEXT_GENERATION.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(previous) => break MaterialGeneration(previous),
                Err(observed) => current = observed,
            }
        };
        self.entries.insert(
            id,
            Registration {
                generation,
                layout,
                paint_owner: Arc::new(()),
            },
        );
        self.revision = self.revision.wrapping_add(1);
        Ok(generation)
    }

    /// Removes only the specified live generation so a late teardown cannot revoke its successor.
    pub fn retire(&mut self, id: MaterialId, generation: MaterialGeneration) -> bool {
        if let Entry::Occupied(entry) = self.entries.entry(id)
            && entry.get().generation == generation
        {
            entry.remove();
            self.revision = self.revision.wrapping_add(1);
            return true;
        }
        false
    }

    /// Resolves a mount candidate against pinned host and descriptor metadata.
    pub fn resolve(
        &self,
        id: MaterialId,
        generation: Option<MaterialGeneration>,
        expected_layout: &MaterialLayoutDigest,
    ) -> Result<MaterialResolution, MaterialRegistryError> {
        if id == MaterialId(0) {
            return Ok(MaterialResolution::Pending);
        }
        let registration = self.registration(id, generation)?;
        if *expected_layout != registration.layout {
            return Err(MaterialRegistryError::LayoutMismatch);
        }
        Ok(MaterialResolution::Ready(MaterialLease {
            id,
            generation: registration.generation,
        }))
    }

    /// Rechecks a prepared or retained lease against the current host generation.
    pub fn accepts(&self, lease: MaterialLease) -> bool {
        self.check_generation(lease.id, lease.generation).is_ok()
    }

    /// Stamp for paint extracted against this registry. Discard a queued list when its stamp changes.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn check_generation(
        &self,
        id: MaterialId,
        generation: MaterialGeneration,
    ) -> Result<(), MaterialRegistryError> {
        self.registration(id, Some(generation)).map(|_| ())
    }

    pub(crate) fn paint_lease(&self, lease: MaterialLease) -> Option<MaterialPaintLease> {
        let entry = self.registration(lease.id, Some(lease.generation)).ok()?;
        Some(MaterialPaintLease::new(lease.id, &entry.paint_owner))
    }

    fn registration(
        &self,
        id: MaterialId,
        generation: Option<MaterialGeneration>,
    ) -> Result<&Registration, MaterialRegistryError> {
        let registration = self
            .entries
            .get(&id)
            .ok_or(MaterialRegistryError::Unregistered)?;
        if generation != Some(registration.generation) {
            return Err(MaterialRegistryError::GenerationMismatch);
        }
        Ok(registration)
    }
}

#[cfg(test)]
mod tests {
    use crate::schema::{UniformSemantic, UniformType};

    use super::*;

    fn field(name: &str, kind: UniformType, offset: u32) -> UniformDescriptor {
        UniformDescriptor {
            name: name.into(),
            kind,
            offset,
            semantic: None,
            required: true,
            default: None,
        }
    }

    #[test]
    fn digest_checks_reflection_and_normalizes_uniform_order() {
        let mut color = field("tint", UniformType::Vec4, 0);
        color.semantic = Some(UniformSemantic::LinearRgba);
        let mut gain = field("intensity", UniformType::Float, 16);
        let digest = MaterialLayoutDigest::from_uniforms(&[color.clone(), gain.clone()]).unwrap();
        gain.required = false;
        assert_eq!(
            MaterialLayoutDigest::from_uniforms(&[gain.clone(), color.clone()]).unwrap(),
            digest,
        );
        assert_eq!(digest.as_str().len(), 64);
        color.semantic = None;
        assert_ne!(
            MaterialLayoutDigest::from_uniforms(&[color.clone(), gain.clone()]).unwrap(),
            digest
        );
        gain.offset = 4;
        assert!(MaterialLayoutDigest::from_uniforms(&[color, gain]).is_err());
        assert!(
            MaterialLayoutDigest::from_uniforms(&[field("bad", UniformType::Vec3, 4)]).is_err()
        );
    }

    #[test]
    fn only_matching_live_generation_and_layout_receive_a_lease() {
        let id = MaterialId(5);
        let layout =
            MaterialLayoutDigest::from_uniforms(&[field("gain", UniformType::Float, 0)]).unwrap();
        let wrong =
            MaterialLayoutDigest::from_uniforms(&[field("gain", UniformType::U32, 0)]).unwrap();
        let mut registry = MaterialRegistry::default();
        assert_eq!(
            registry.register(MaterialId(0), layout.clone()),
            Err(MaterialRegistryError::ReservedId)
        );
        assert_eq!(
            registry.resolve(MaterialId(0), None, &layout),
            Ok(MaterialResolution::Pending)
        );
        assert_eq!(
            registry.resolve(id, None, &layout),
            Err(MaterialRegistryError::Unregistered)
        );

        let old = registry.register(id, layout.clone()).unwrap();
        assert_eq!(
            registry.resolve(id, None, &layout),
            Err(MaterialRegistryError::GenerationMismatch)
        );
        assert_eq!(
            registry.resolve(id, Some(old), &wrong),
            Err(MaterialRegistryError::LayoutMismatch)
        );
        let MaterialResolution::Ready(old_lease) =
            registry.resolve(id, Some(old), &layout).unwrap()
        else {
            panic!("expected ready material");
        };
        assert_eq!(old_lease.id(), id);
        assert!(registry.accepts(old_lease));

        let new = registry.register(id, layout.clone()).unwrap();
        assert!(!registry.accepts(old_lease));
        assert!(!registry.retire(id, old));
        assert_eq!(
            registry.resolve(id, Some(old), &layout),
            Err(MaterialRegistryError::GenerationMismatch)
        );
        let MaterialResolution::Ready(new_lease) =
            registry.resolve(id, Some(new), &layout).unwrap()
        else {
            panic!("expected ready replacement");
        };
        let mut other = MaterialRegistry::default();
        other.register(id, layout.clone()).unwrap();
        assert!(!other.accepts(new_lease));
        assert!(registry.retire(id, new));
        assert!(!registry.accepts(new_lease));
    }
}
