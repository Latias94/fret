//! Host-supplied asset inventory and a skinnable reference picker.
//!
//! Compile the picker skin with [`fret_base::CONTROL_TAGS`] and [`ASSET_PICKER_TAG`]. Mount it
//! with change tracking and attach it to the surface's [`fret_base::BaseRuntime`]. Pass the picker
//! root and a caller-authored [`fret_base::TreeViewSkin`] to [`AssetPicker::attach`]. The host
//! supplies the current reflected value and inventory to [`AssetPicker::refresh`] and calls
//! [`AssetPicker::refresh_layout`] after layout or programmatic scrolling.
//!
//! Route input through [`AssetPicker::dispatch`] and accessibility requests through
//! [`AssetPicker::dispatch_semantic`]. Drain the normal [`fret_data::DataStore`] action queue.
//! [`AssetPicker::request`] recognizes this instance's pick, clear, and drop intents.
//! Call [`AssetCatalog::resolve_assignment`] against each live destination field, then let the
//! document apply and record the edit. Resolve a quick-pick draft with
//! [`AssetPickerRequest::acknowledge`] and publish the committed value with `refresh`. The catalog
//! can also validate reflected references independently of any UI or picker.

#![warn(missing_docs)]

mod browser;
mod picker;

use std::{collections::BTreeMap, collections::HashMap, error::Error, fmt};

use fret_base::WriteRejection;
use fret_core::{
    DragEffect,
    input::{DragKindId, DragPayload},
};
use fret_data::{FieldKind, UiValue, reflect::SmolStr};

pub use picker::{
    ASSET_CLEAR_ACTION, ASSET_PICK_ACTION, ASSET_PICKER_TAG, AssetPicker, AssetPickerConfig,
    AssetPickerError, AssetPickerParts, AssetPickerRequest,
};

/// Drag kind for a single project-scoped asset ID.
pub const ASSET_DRAG: DragKindId = DragKindId(u32::from_be_bytes(*b"FAST"));

/// A project-scoped identity. The host may restore a deleted asset with its original ID.
/// Each ID is reserved for that asset for the lifetime of the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId(pub u64);

impl AssetId {
    fn from_drag_payload(payload: &DragPayload) -> Option<Self> {
        let [handle] = *payload.handles.as_slice() else {
            return None;
        };
        (payload.kind == ASSET_DRAG).then_some(Self(handle))
    }

    fn from_key(key: &str) -> Option<Self> {
        key.parse().ok().map(Self)
    }
}

/// Creates a link payload that can transfer between surfaces of the same project.
pub fn asset_drag_payload(id: AssetId) -> DragPayload {
    DragPayload {
        effect: DragEffect::Link,
        ..DragPayload::new(ASSET_DRAG, id.0)
    }
}

/// Inventory record used to validate assignments and display picker results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetInfo {
    /// Stable project identity for picks and drag handles.
    pub id: AssetId,
    /// Stable string stored by [`FieldKind::Asset`]. An empty string clears the field.
    pub reference: SmolStr,
    /// Display name used in picker rows and search.
    pub name: SmolStr,
    /// Asset category checked against the reflected destination field.
    pub asset_type: SmolStr,
}

/// Inserting this record would make the project inventory ambiguous.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AssetCatalogError {
    /// The ID is already present in this catalog.
    DuplicateId(AssetId),
    /// The persisted reference is already assigned to another record.
    DuplicateReference(SmolStr),
    /// An empty reference is reserved for a cleared field.
    EmptyReference,
}

impl fmt::Display for AssetCatalogError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateId(id) => write!(output, "Duplicate asset ID {}", id.0),
            Self::DuplicateReference(reference) => {
                write!(output, "Duplicate asset reference `{reference}`")
            }
            Self::EmptyReference => output.write_str("Asset references must be nonempty"),
        }
    }
}

impl Error for AssetCatalogError {}

/// A proposed write to one reflected asset reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetAssignment {
    /// Set the field to the current reference for this asset.
    Set(AssetId),
    /// Set the field to an empty reference.
    Clear,
}

/// The current presentation of a persisted reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AssetReference<'a> {
    /// The field is cleared.
    Empty,
    /// The asset is in the catalog and satisfies the destination type.
    Resolved(&'a AssetInfo),
    /// The persisted reference has no live inventory record.
    Missing(&'a str),
    /// The asset is present but its type is incompatible with the destination.
    Incompatible(&'a AssetInfo),
}

#[derive(Debug)]
struct Entry {
    info: AssetInfo,
    // Decimal strings carry the full u64 range through authored row keys and action payloads.
    key: SmolStr,
    search: [String; 3],
}

/// In-memory inventory for one project. Picks and drag handles resolve against the live inventory.
#[derive(Debug, Default)]
pub struct AssetCatalog {
    assets: BTreeMap<AssetId, Entry>,
    references: HashMap<SmolStr, AssetId>,
}

impl AssetCatalog {
    /// Builds a catalog from records with unique IDs and nonempty, unique references.
    pub fn new(assets: impl IntoIterator<Item = AssetInfo>) -> Result<Self, AssetCatalogError> {
        let mut catalog = Self::default();
        for asset in assets {
            catalog.insert(asset)?;
        }
        Ok(catalog)
    }

    /// Adds a record after checking the ID and persisted reference for duplicates.
    pub fn insert(&mut self, info: AssetInfo) -> Result<(), AssetCatalogError> {
        if info.reference.is_empty() {
            return Err(AssetCatalogError::EmptyReference);
        }
        if self.assets.contains_key(&info.id) {
            return Err(AssetCatalogError::DuplicateId(info.id));
        }
        if self.references.contains_key(&info.reference) {
            return Err(AssetCatalogError::DuplicateReference(info.reference));
        }
        let search =
            [&info.name, &info.reference, &info.asset_type].map(|text| text.to_lowercase());
        let key = info.id.0.to_string().into();
        self.references.insert(info.reference.clone(), info.id);
        self.assets.insert(info.id, Entry { info, key, search });
        Ok(())
    }

    /// Removes an inventory record and frees its reference for a later insertion.
    pub fn remove(&mut self, id: AssetId) -> Option<AssetInfo> {
        let info = self.assets.remove(&id)?.info;
        self.references.remove(&info.reference);
        Some(info)
    }

    /// Looks up an asset by its project ID.
    pub fn get(&self, id: AssetId) -> Option<&AssetInfo> {
        self.assets.get(&id).map(|entry| &entry.info)
    }

    /// Looks up an asset by the reference stored in a reflected field.
    pub fn by_reference(&self, reference: &str) -> Option<&AssetInfo> {
        self.get(*self.references.get(reference)?)
    }

    /// Matches compatible types and a case-insensitive substring of the name, reference, or type.
    /// Results are ordered by asset ID.
    pub fn query<'a>(
        &'a self,
        field: &'a FieldKind,
        query: &str,
    ) -> impl Iterator<Item = &'a AssetInfo> + 'a {
        self.matches(field, query).map(|entry| &entry.info)
    }

    fn matches<'a>(
        &'a self,
        field: &'a FieldKind,
        query: &str,
    ) -> impl Iterator<Item = &'a Entry> + 'a {
        let kind = asset_kind(field);
        let query = query.trim().to_lowercase();
        self.assets.values().filter(move |entry| {
            kind.is_some_and(|kind| kind.accepts_asset_type(&entry.info.asset_type))
                && (query.is_empty() || entry.search.iter().any(|text| text.contains(&query)))
        })
    }

    /// Classifies a persisted reference without changing it. An unresolved ID can be restored
    /// by the host later while the original reference remains visible.
    pub fn reference_state<'a>(
        &'a self,
        field: &FieldKind,
        reference: &'a str,
    ) -> AssetReference<'a> {
        if reference.is_empty() {
            return AssetReference::Empty;
        }
        match self.by_reference(reference) {
            Some(info) if accepts_type(field, &info.asset_type) => AssetReference::Resolved(info),
            Some(info) => AssetReference::Incompatible(info),
            None => AssetReference::Missing(reference),
        }
    }

    /// Resolves a picker or drop intent against the destination field's current schema.
    /// Use the result as the proposed string value in the host's document transaction.
    pub fn resolve_assignment(
        &self,
        field: &FieldKind,
        assignment: AssetAssignment,
    ) -> Result<&str, WriteRejection> {
        let kind = require_asset_kind(field)?;
        match assignment {
            AssetAssignment::Clear => Ok(""),
            AssetAssignment::Set(id) => {
                let info = self.get(id).ok_or_else(|| {
                    rejection("asset-missing", format!("Asset {} is unavailable", id.0))
                })?;
                check_type(kind, info)?;
                Ok(&info.reference)
            }
        }
    }

    /// Checks one reference proposed for a reflected asset field. Empty references are valid.
    pub fn validate_reference(
        &self,
        field: &FieldKind,
        reference: &str,
    ) -> Result<(), WriteRejection> {
        let kind = require_asset_kind(field)?;
        if reference.is_empty() {
            return Ok(());
        }
        let info = self.by_reference(reference).ok_or_else(|| {
            rejection(
                "asset-missing",
                format!("Asset `{reference}` is unavailable"),
            )
        })?;
        check_type(kind, info)
    }

    /// Checks all asset leaves in a reflected value, including optional and collection payloads.
    /// Pair with reflection's own shape and writability preflight before applying a write.
    pub fn validate_references(
        &self,
        field: &FieldKind,
        value: &UiValue,
    ) -> Result<(), WriteRejection> {
        let mut result = Ok(());
        if field.asset_references_match(value, &mut |reference, kind| {
            result = self.validate_reference(kind, reference);
            result.is_ok()
        }) {
            Ok(())
        } else {
            result.and(Err(rejection(
                "asset-value",
                "An asset reference must be a string",
            )))
        }
    }
}

fn asset_kind(mut field: &FieldKind) -> Option<&FieldKind> {
    while let FieldKind::Optional(inner) = field {
        field = inner;
    }
    matches!(field, FieldKind::Asset { .. }).then_some(field)
}

fn require_asset_kind(field: &FieldKind) -> Result<&FieldKind, WriteRejection> {
    asset_kind(field).ok_or_else(|| rejection("asset-field", "The field does not store an asset"))
}

fn accepts_type(field: &FieldKind, asset_type: &str) -> bool {
    asset_kind(field).is_some_and(|kind| kind.accepts_asset_type(asset_type))
}

fn check_type(kind: &FieldKind, info: &AssetInfo) -> Result<(), WriteRejection> {
    if kind.accepts_asset_type(&info.asset_type) {
        Ok(())
    } else {
        Err(rejection(
            "asset-type",
            format!(
                "The field does not accept assets of type `{}`",
                info.asset_type
            ),
        ))
    }
}

fn rejection(code: &str, message: impl Into<SmolStr>) -> WriteRejection {
    WriteRejection {
        code: code.into(),
        message: message.into(),
    }
}
