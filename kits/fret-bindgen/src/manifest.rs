use std::collections::BTreeMap;

use fret_data::{BlueprintNode, UiBlueprint, asset::AssetUri, schema::TypeGraph};

use crate::{ActionHandle, Name, SchemaHash, SymbolAnchor, paths::Handles};

/// Linked host contracts and source pins for a generated module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BindingManifest {
    pub schema_hash: SchemaHash,
    pub engine_schema_digest: Option<String>,
    /// Visible source type names mapped to generated Rust declarations.
    pub types: BTreeMap<String, String>,
    /// Nominal Rust and wire shape signatures, keyed by source type name.
    pub type_signatures: BTreeMap<String, String>,
    /// Exact enum case spellings and payloads, keyed by the visible enum name.
    pub enum_payloads: BTreeMap<String, BTreeMap<String, BindingPayload>>,
    pub paths: Vec<BindingPath>,
    /// Host action names and their exact wire payload shapes.
    pub actions: BTreeMap<String, BindingPayload>,
    pub templates: BTreeMap<String, TemplateContract>,
    pub slots: Vec<String>,
    pub assets: Vec<String>,
    /// Ordered import projections, including the loaded root.
    pub dependencies: Vec<DependencyPin>,
    /// Source links for the definitions emitted in the generated Rust file.
    pub symbols: Vec<SymbolAnchor>,
}

/// The shape declared by an action or an enum case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingPayload {
    Unit,
    Tuple {
        source_type: String,
        rust_type: String,
    },
    NamedFields(Vec<BindingPayloadField>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingPayloadField {
    /// Exact wire spelling, even when the Rust field needs keyword escaping.
    pub name: String,
    pub source_type: String,
    pub rust_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingPath {
    pub name: String,
    pub owner: Option<String>,
    pub channel: Option<usize>,
    pub writable: bool,
    pub rust_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateContract {
    pub parameters: Vec<ParameterContract>,
    pub events: BTreeMap<String, Option<String>>,
    pub outputs: BTreeMap<String, String>,
    pub forward_groups: Vec<String>,
    pub slots: Vec<String>,
    pub public_parts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterContract {
    pub name: String,
    pub source_type: String,
    pub required: bool,
    pub mode: ParameterMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterMode {
    Read,
    InOut,
    RequireWriter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyPin {
    pub uri: AssetUri,
    pub revision: u64,
    pub namespace: String,
}

impl BindingManifest {
    pub(super) fn new(
        blueprint: &UiBlueprint,
        handles: &Handles,
        actions: &[ActionHandle],
        slots: &[Name],
        assets: &[Name],
    ) -> Self {
        Self {
            paths: handles
                .paths
                .iter()
                .map(|path| BindingPath {
                    name: path.base.clone(),
                    owner: None,
                    channel: path.channel.map(|channel| channel.index()),
                    writable: path.writable,
                    rust_type: path.ty.as_ref().map(|ty| ty.rust().to_owned()),
                })
                .chain(handles.locals.iter().map(|path| BindingPath {
                    name: path.state.clone(),
                    owner: Some(path.owner.clone()),
                    channel: path.channel.map(|channel| channel.index()),
                    writable: path.writable,
                    rust_type: path.ty.as_ref().map(|ty| ty.rust().to_owned()),
                }))
                .collect(),
            actions: actions
                .iter()
                .map(|action| (action.name.source.clone(), action.payload.manifest()))
                .collect(),
            slots: slots.iter().map(|name| name.source.clone()).collect(),
            assets: assets.iter().map(|name| name.source.clone()).collect(),
            dependencies: blueprint
                .dependencies
                .iter()
                .map(|dependency| DependencyPin {
                    uri: dependency.uri.clone(),
                    revision: dependency.rev,
                    namespace: dependency.namespace.to_string(),
                })
                .collect(),
            ..Self::default()
        }
    }
}

impl TemplateContract {
    pub(super) fn from_template(template: &BlueprintNode, graph: &TypeGraph) -> Self {
        let mut parameters = Vec::new();
        let mut events = BTreeMap::new();
        let mut outputs = BTreeMap::new();
        for child in &template.children {
            let Some(name) = child.arg(0).and_then(|entry| entry.as_str()) else {
                continue;
            };
            let ty = graph
                .declaration_type(child.span)
                .and_then(|_| child.prop("@type")?.as_str())
                .map(str::to_owned);
            match child.tag.as_str() {
                "param" => {
                    if let Some(source_type) = ty {
                        let mode = if child.prop("inout-required").is_some() {
                            ParameterMode::RequireWriter
                        } else if child.prop("inout").is_some() {
                            ParameterMode::InOut
                        } else {
                            ParameterMode::Read
                        };
                        parameters.push(ParameterContract {
                            name: name.to_owned(),
                            source_type,
                            required: child.prop("required").is_some(),
                            mode,
                        });
                    }
                }
                "event" => {
                    events.insert(name.to_owned(), ty);
                }
                "out" => {
                    if let Some(ty) = ty {
                        outputs.insert(name.to_owned(), ty);
                    }
                }
                _ => {}
            }
        }
        let mut slots = Default::default();
        super::collect_slots(&template.children, false, &mut slots);
        let mut parts = std::collections::BTreeSet::new();
        let mut pending: Vec<_> = template.children.iter().collect();
        while let Some(node) = pending.pop() {
            parts.extend(
                node.entries
                    .iter()
                    .filter_map(|entry| entry.name.as_deref()?.strip_prefix("@export-part:")),
            );
            pending.extend(node.children.iter());
        }
        Self {
            parameters,
            events,
            outputs,
            forward_groups: template
                .prop("@props-pack")
                .and_then(|entry| entry.as_str())
                .into_iter()
                .flat_map(|groups| groups.split(','))
                .map(str::to_owned)
                .collect(),
            slots: slots.into_iter().map(str::to_owned).collect(),
            public_parts: parts.into_iter().map(str::to_owned).collect(),
        }
    }
}
