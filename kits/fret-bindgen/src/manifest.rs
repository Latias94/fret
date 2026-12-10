use std::collections::BTreeMap;

use fret_data::{UiBlueprint, asset::AssetUri};

use crate::{ActionHandle, HostSchemaHash, SymbolAnchor, paths::PathHandle};

/// Linked host contracts and source pins for a generated module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BindingManifest {
    pub schema_hash: HostSchemaHash,
    pub engine_schema_digest: Option<String>,
    /// Rust types materialized from public host bus types.
    pub type_signatures: BTreeMap<String, String>,
    pub paths: Vec<BindingPath>,
    pub actions: BTreeMap<String, BindingPayload>,
    /// App-wide entry ports, in verified ABI table order.
    pub entry_ports: Vec<EntryPort>,
    pub dependencies: Vec<DependencyPin>,
    pub symbols: Vec<SymbolAnchor>,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryPortKind {
    Parameter = 0,
    Event = 1,
    Output = 2,
}

/// A verified `EntryPortDesc` projected into the generated host contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPort {
    pub entry_hash: u64,
    pub name_hash: u64,
    pub type_layout_hash: u64,
    pub kind: EntryPortKind,
    pub required: bool,
    pub inout: bool,
    pub id: u16,
}

/// The shape declared by a public action.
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
    pub name: String,
    pub source_type: String,
    pub rust_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingPath {
    pub name: String,
    pub writable: bool,
    pub rust_type: String,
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
        paths: &[PathHandle],
        actions: &[ActionHandle],
    ) -> Self {
        Self {
            paths: paths
                .iter()
                .map(|path| BindingPath {
                    name: path.name.source.clone(),
                    writable: path.writable,
                    rust_type: path.ty.rust().to_owned(),
                })
                .collect(),
            actions: actions
                .iter()
                .map(|action| (action.name.source.clone(), action.payload.manifest()))
                .collect(),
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
