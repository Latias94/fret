//! Versioned pins for the engine's data-only authoring schema.

use serde::{Deserialize, Serialize};

use super::{
    DESCRIPTOR_SCHEMA, DescriptorCatalog, DescriptorError, PropertyEffect, StyleGroup,
    canonical_json as json, effective, property_aliases, sha256,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagPin {
    pub package: String,
    pub key: String,
    pub contract: u32,
    pub descriptor: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineSchemaManifest {
    pub descriptor_schema: u32,
    pub engine_contract: u32,
    pub tags: Vec<TagPin>,
    pub general_properties: String,
    pub intrinsics: String,
    pub codecs: String,
    pub directives: String,
    pub effects: String,
    pub capabilities: String,
    pub reflection: String,
}

/// Digests of registry snapshots supplied by the linking environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineRegistryPins {
    pub intrinsics: String,
    pub codecs: String,
    pub directives: String,
    pub capabilities: String,
    pub reflection: String,
}

impl EngineSchemaManifest {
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

    pub fn canonical_json(&self) -> String {
        json::to_string(self)
    }

    pub fn digest(&self) -> String {
        sha256::digest(self.canonical_json().as_bytes())
    }
}

fn pin_order(left: &TagPin, right: &TagPin) -> std::cmp::Ordering {
    left.package
        .encode_utf16()
        .cmp(right.package.encode_utf16())
        .then_with(|| left.key.encode_utf16().cmp(right.key.encode_utf16()))
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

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
