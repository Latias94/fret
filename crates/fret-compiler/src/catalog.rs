//! The authoring contracts the compiler reads from a custom-control catalog.

mod json;

use std::{collections::BTreeSet, fmt, sync::Arc};

use serde::Deserialize;

use crate::{CompilerDiagnostic, PackageFs, linker::LinkedProgram};
use json::JsonValue;

/// Compile-time contracts exported by a host's custom controls.
#[derive(Clone, Debug, Default)]
pub struct ControlCatalog(Arc<[Control]>);

/// A malformed or ambiguous compiler control catalog.
#[derive(Debug)]
pub struct CatalogError(String);

impl fmt::Display for CatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CatalogError {}

impl serde::de::Error for CatalogError {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self(message.to_string())
    }
}

impl ControlCatalog {
    /// Reads a descriptor, a descriptor array, or a catalog keyed by `package::key`.
    /// An envelope can wrap the array or map, and entries can be wrapped with a digest.
    /// The compiler projects the fields used in source checking. Authoring tools can
    /// additionally validate digest pins and the host's complete registration metadata.
    pub fn from_json(source: &str) -> Result<Self, CatalogError> {
        if source.len() > 8 * 1024 * 1024 {
            return Err(CatalogError(
                "control catalog exceeds the 8 MiB source limit".into(),
            ));
        }
        let mut value = json::parse(source)?;
        if let JsonValue::Object(fields) = &mut value
            && let Some(entries) = fields.remove("descriptors")
        {
            if !matches!(fields.remove("schema"), Some(JsonValue::Integer(1))) || !fields.is_empty()
            {
                return Err(CatalogError("invalid control catalog envelope".into()));
            }
            value = entries;
        }
        let controls: Vec<_> = match value {
            JsonValue::Array(entries) => entries
                .into_iter()
                .map(|value| Control::read(None, value))
                .collect::<Result<_, _>>()?,
            JsonValue::Object(fields)
                if !fields.contains_key("schema") && !fields.contains_key("descriptor") =>
            {
                fields
                    .into_iter()
                    .map(|(key, value)| Control::read(Some(&key), value))
                    .collect::<Result<_, _>>()?
            }
            value => vec![Control::read(None, value)?],
        };
        let mut names = BTreeSet::new();
        for control in &controls {
            if !names.insert(controller_key(&control.key)) {
                return Err(CatalogError(format!("ambiguous control `{}`", control.key)));
            }
        }
        Ok(Self(controls.into()))
    }
}

/// Normalizes the name used to match `wraps headless::*` with a registration.
/// Bare catalog tags use their exact authored spelling.
pub fn controller_key(name: &str) -> String {
    let name = if name == "base_button" {
        "button"
    } else {
        name
    };
    name.chars()
        .filter(|character| !matches!(character, '_' | '-'))
        .map(|character| character.to_ascii_lowercase())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ControlId(usize, usize);

pub(crate) struct PackageCatalogs {
    catalogs: Vec<ControlCatalog>,
    root: usize,
}

impl PackageCatalogs {
    pub(crate) fn load(
        fs: &dyn PackageFs,
        program: &LinkedProgram,
        supplied: Option<&ControlCatalog>,
    ) -> (Self, Vec<CompilerDiagnostic>) {
        let mut diagnostics = Vec::new();
        let catalogs = program
            .packages
            .iter()
            .enumerate()
            .map(|(index, package)| {
                if index == program.root
                    && let Some(catalog) = supplied
                {
                    return catalog.clone();
                }
                let Some(controls) = &package.manifest.controls else {
                    return ControlCatalog::default();
                };
                let path = if package.root.is_empty() {
                    controls.catalog.clone()
                } else {
                    format!(
                        "{}/{}",
                        package.root.trim_end_matches('/'),
                        controls.catalog
                    )
                };
                let catalog = fs
                    .read_utf8(&path)
                    .ok_or_else(|| CatalogError("cannot read control catalog as UTF-8".into()))
                    .and_then(|source| ControlCatalog::from_json(&source));
                catalog.unwrap_or_else(|error| {
                    diagnostics.push(CompilerDiagnostic::error(
                        "E608",
                        path,
                        None,
                        error.to_string(),
                    ));
                    ControlCatalog::default()
                })
            })
            .collect();
        (
            Self {
                catalogs,
                root: program.root,
            },
            diagnostics,
        )
    }

    pub(crate) fn resolve(&self, package: usize, name: &str) -> Option<ControlId> {
        let wrapped = name.strip_prefix("headless::").map(controller_key);
        let qualified = name.split_once("::");
        let [local, root] = [package, self.root];
        std::iter::once(local)
            .chain((root != local).then_some(root))
            .find_map(|index| {
                self.catalogs
                    .get(index)?
                    .0
                    .iter()
                    .position(|control| {
                        if let Some(key) = &wrapped {
                            controller_key(&control.key) == *key
                        } else if let Some((package, key)) = qualified {
                            control.package == package && control.key == key
                        } else {
                            control.key == name
                        }
                    })
                    .map(|control| ControlId(index, control))
            })
    }

    pub(crate) fn get(&self, id: ControlId) -> Option<&Control> {
        self.catalogs.get(id.0)?.0.get(id.1)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Control {
    schema: u32,
    package: String,
    pub(crate) key: String,
    pub(crate) positional: Option<String>,
    pub(crate) properties: Vec<Property>,
    pub(crate) parts: Vec<Part>,
    pub(crate) events: Vec<Event>,
    pub(crate) outputs: Vec<Output>,
    pub(crate) variants: Vec<Variant>,
    pub(crate) types: Vec<Record>,
    #[serde(default)]
    pub(crate) property_coercions: Vec<Coercion>,
}

impl Control {
    fn read(key: Option<&str>, mut value: JsonValue) -> Result<Self, CatalogError> {
        if let JsonValue::Object(fields) = &mut value
            && let Some(descriptor) = fields.remove("descriptor")
        {
            if !matches!(fields.remove("digest"), Some(JsonValue::String(_))) || !fields.is_empty()
            {
                return Err(CatalogError("invalid pinned control descriptor".into()));
            }
            value = descriptor;
        }
        let control = Self::deserialize(value)?;
        if control.schema != 1 || control.key.is_empty() || control.package.is_empty() {
            return Err(CatalogError(
                "invalid control descriptor identity or schema".into(),
            ));
        }
        if key.is_some_and(|key| key != format!("{}::{}", control.package, control.key)) {
            return Err(CatalogError(
                "catalog key does not match the control descriptor".into(),
            ));
        }
        let mut names = BTreeSet::new();
        if control.properties.iter().any(|property| {
            std::iter::once(&property.key)
                .chain(&property.aliases)
                .any(|key| !names.insert(source_key(key)))
        }) {
            return Err(CatalogError(format!(
                "ambiguous property on `{}`",
                control.key
            )));
        }
        Ok(control)
    }

    pub(crate) fn property(&self, name: &str) -> Option<&Property> {
        self.properties.iter().find(|property| {
            std::iter::once(&property.key)
                .chain(&property.aliases)
                .any(|key| source_key(key) == name)
        })
    }
}

pub(crate) fn source_key(name: &str) -> String {
    name.replace('-', "_")
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Property {
    pub(crate) key: String,
    #[serde(flatten)]
    pub(crate) ty: ValueType,
    #[serde(default)]
    pub(crate) aliases: Vec<String>,
    #[serde(default)]
    pub(crate) required: bool,
    pub(crate) modes: Vec<Mode>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Mode {
    Fixed,
    Read,
    Write,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ValueType {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) nullable: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Event {
    pub(crate) key: String,
    pub(crate) payload: Payload,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum Payload {
    None {},
    Value(ValueType),
    Fields { fields: Vec<EventField> },
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct EventField {
    pub(crate) name: String,
    #[serde(flatten)]
    pub(crate) ty: ValueType,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Output {
    pub(crate) key: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) visibility: String,
    #[serde(rename = "use")]
    pub(crate) usage: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Variant {
    pub(crate) id: String,
    pub(crate) cases: Vec<VariantCase>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct VariantCase {
    pub(crate) name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Record {
    pub(crate) id: String,
    pub(crate) fields: Vec<RecordField>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct RecordField {
    pub(crate) key: String,
    #[serde(flatten)]
    pub(crate) ty: ValueType,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Coercion {
    pub(crate) property: String,
    #[serde(default)]
    pub(crate) runtime: String,
    pub(crate) conversion: Conversion,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Conversion {
    DurationToMs,
    LengthPxToF64,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Part {
    pub(crate) id: String,
    pub(crate) min: usize,
    pub(crate) max: Option<usize>,
    pub(crate) placement: Placement,
    pub(crate) parent: Option<String>,
    pub(crate) required_when: Option<String>,
    pub(crate) pair: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Placement {
    Root,
    Descendant,
    Child,
    DescendantOf,
    ChildOrChildOf,
}
