//! Versioned pins for the engine's data-only authoring schema.

use serde::{Deserialize, Serialize};

use super::{
    DESCRIPTOR_SCHEMA, DescriptorCatalog, DescriptorError, PropertyEffect, StyleGroup,
    canonical_json as json, effective, property_aliases, sha256,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Version and descriptor digest for an admitted tag.
pub struct TagPin {
    /// Package owning the tag.
    pub package: String,
    /// Stable key of the tag within the package.
    pub key: String,
    /// Behavior contract revision.
    pub contract: u32,
    /// SHA-256 digest of the canonical tag descriptor JSON.
    pub descriptor: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Compatibility pins for the engine and its linked authoring registries.
pub struct EngineSchemaManifest {
    /// Revision of the JSON tag descriptor format.
    pub descriptor_schema: u32,
    /// Revision used by the engine to identify its runtime contract.
    pub engine_contract: u32,
    /// Pinned tag behaviors in canonical order.
    pub tags: Vec<TagPin>,
    /// Digest of the common property registry.
    pub general_properties: String,
    /// Digest of the expression intrinsic registry.
    pub intrinsics: String,
    /// Digest of the registered wire codecs.
    pub codecs: String,
    /// Digest of the authored directive registry.
    pub directives: String,
    /// Digest of the declared property effects.
    pub effects: String,
    /// Digest of the host capability registry.
    pub capabilities: String,
    /// Digest of the reflection registry.
    pub reflection: String,
}

/// Digests of registry snapshots supplied by the linking environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineRegistryPins {
    /// Digest of the expression intrinsic registry.
    pub intrinsics: String,
    /// Digest of the registered wire codecs.
    pub codecs: String,
    /// Digest of the authored directive registry.
    pub directives: String,
    /// Digest of the host capability registry.
    pub capabilities: String,
    /// Digest of the reflection registry.
    pub reflection: String,
}

impl EngineSchemaManifest {
    /// Builds a pinned manifest from a tag catalog and host registry digests.
    pub fn from_catalog(
        engine_contract: u32,
        catalog: &DescriptorCatalog,
        pins: EngineRegistryPins,
    ) -> Result<Self, DescriptorError> {
        let mut tags: Vec<_> = catalog
            .iter()
            .map(|tag| TagPin {
                package: tag.package.clone(),
                key: tag.key.clone(),
                contract: tag.contract,
                descriptor: tag.digest(),
            })
            .collect();
        tags.sort_unstable_by(pin_order);
        let manifest = Self {
            descriptor_schema: DESCRIPTOR_SCHEMA,
            engine_contract,
            tags,
            general_properties: general_properties_digest(),
            effects: property_effects_digest(),
            intrinsics: pins.intrinsics,
            codecs: pins.codecs,
            directives: pins.directives,
            capabilities: pins.capabilities,
            reflection: pins.reflection,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Parses a manifest from strict JSON and checks canonical stability.
    pub fn from_json(source: &str) -> Result<Self, DescriptorError> {
        let value = json::parse_descriptor_json(source)
            .map_err(|error| DescriptorError(error.to_string()))?;
        let manifest =
            Self::deserialize(value).map_err(|error| DescriptorError(error.to_string()))?;
        manifest.validate()?;
        let round_trip = json::parse_descriptor_json(&manifest.canonical_json())
            .and_then(Self::deserialize)
            .map_err(|error| DescriptorError(error.to_string()))?;
        if manifest != round_trip {
            return Err(DescriptorError(
                "typed manifest changes under JCS canonicalization".into(),
            ));
        }
        Ok(manifest)
    }

    /// Validates the revision, digest spellings, and tag pin order.
    pub fn validate(&self) -> Result<(), DescriptorError> {
        if self.descriptor_schema != DESCRIPTOR_SCHEMA {
            return Err(DescriptorError("unknown manifest descriptor schema".into()));
        }
        if !self
            .tags
            .windows(2)
            .all(|pins| pin_order(&pins[0], &pins[1]).is_lt())
        {
            return Err(DescriptorError(
                "manifest tag pins must be ordered and unique".into(),
            ));
        }
        if !self.tags.iter().all(|tag| {
            !tag.package.is_empty() && !tag.key.is_empty() && valid_digest(&tag.descriptor)
        }) || ![
            &self.general_properties,
            &self.intrinsics,
            &self.codecs,
            &self.directives,
            &self.effects,
            &self.capabilities,
            &self.reflection,
        ]
        .into_iter()
        .all(|digest| valid_digest(digest))
        {
            return Err(DescriptorError(
                "invalid manifest registry or tag pin".into(),
            ));
        }
        Ok(())
    }

    /// Serializes the manifest using canonical JSON.
    pub fn canonical_json(&self) -> String {
        json::to_string(self)
    }

    /// Returns the SHA-256 digest of the canonical manifest.
    pub fn digest(&self) -> String {
        sha256::digest(self.canonical_json().as_bytes())
    }
}

fn pin_order(left: &TagPin, right: &TagPin) -> std::cmp::Ordering {
    json::compare_keys(&left.package, &right.package)
        .then_with(|| json::compare_keys(&left.key, &right.key))
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns the digest of the effective common property and style groups.
pub fn general_properties_digest() -> String {
    #[derive(Serialize)]
    struct Property {
        id: &'static str,
        kind: String,
        spellings: Vec<&'static str>,
    }
    #[derive(Serialize)]
    struct Group {
        id: &'static str,
        source: &'static str,
        properties: Vec<&'static str>,
    }
    #[derive(Serialize)]
    struct Registry {
        properties: Vec<Property>,
        groups: Vec<Group>,
    }
    let mut common: Vec<_> = effective::common_properties("").collect();
    common.sort_unstable_by_key(|property| property.name);
    let properties = common
        .iter()
        .map(|property| {
            let mut spellings: Vec<_> = property_aliases("", property.name).collect();
            spellings.push(property.name);
            spellings.sort_unstable();
            Property {
                id: property.name,
                kind: format!("{:?}", property.kind),
                spellings,
            }
        })
        .collect();
    let groups = StyleGroup::ALL
        .into_iter()
        .map(|group| Group {
            id: group.id(),
            source: group.source_name(),
            properties: common
                .iter()
                .filter_map(|property| {
                    effective::property_effects("", property.name)
                        .1
                        .contains(&group)
                        .then_some(property.name)
                })
                .collect(),
        })
        .collect();
    sha256::digest(json::to_string(&Registry { properties, groups }).as_bytes())
}

/// Returns the digest of the effective property-to-effect mappings.
pub fn property_effects_digest() -> String {
    use PropertyEffect::*;
    #[derive(Serialize)]
    struct Group {
        id: &'static str,
        allowed_effects: &'static [PropertyEffect],
    }
    #[derive(Serialize)]
    struct Property {
        id: &'static str,
        effects: &'static [PropertyEffect],
    }
    #[derive(Serialize)]
    struct Snapshot {
        effects: Vec<Effect>,
        properties: Vec<Property>,
        groups: Vec<Group>,
    }
    #[derive(Serialize)]
    struct Effect {
        id: PropertyEffect,
        semantics: &'static str,
    }
    let effects = [
        (A11y, "accessible projection"),
        (Control, "controller state or policy"),
        (Hit, "input eligibility, hit geometry or ordering"),
        (Identity, "retained identity or ownership"),
        (Layout, "box layout or intrinsic measurement"),
        (Match, "selector membership"),
        (Paint, "paint or compositing"),
        (Privacy, "taint or privacy boundary"),
    ]
    .into_iter()
    .map(|(id, semantics)| Effect { id, semantics })
    .collect();
    let mut properties: Vec<_> = effective::common_properties("")
        .map(|property| Property {
            id: property.name,
            effects: effective::property_effects("", property.name).0,
        })
        .collect();
    properties.sort_unstable_by_key(|property| property.id);
    let groups = StyleGroup::ALL
        .into_iter()
        .map(|group| Group {
            id: group.id(),
            allowed_effects: group.allowed_effects(),
        })
        .collect();
    sha256::digest(
        json::to_string(&Snapshot {
            effects,
            properties,
            groups,
        })
        .as_bytes(),
    )
}
