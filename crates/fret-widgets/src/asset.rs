//! Project asset metadata and typed assignment for Studio asset pickers.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use fret_core::{
    DragEffect, UiAction, UiValue,
    input::{DragKindId, DragPayload},
};
use fret_data::{DataStore, FieldKind};
use smol_str::SmolStr;
use thiserror::Error;

pub const ASSET_DRAG: DragKindId = DragKindId(u32::from_be_bytes(*b"FAST"));
pub const ASSET_CHOOSE_ACTION: &str = "fret-ui-studio.asset.choose";
pub const ASSET_PICK_ACTION: &str = "fret-ui-studio.asset.pick";
pub const ASSET_CLEAR_ACTION: &str = "fret-ui-studio.asset.clear";

/// A project-scoped identity that the host must never recycle for a different asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId(pub u64);

impl AssetId {
    pub fn from_drag_payload(payload: &DragPayload) -> Option<Self> {
        let [id] = *payload.handles.as_slice() else {
            return None;
        };
        (payload.kind == ASSET_DRAG).then_some(Self(id))
    }
}

/// Creates a one-asset link payload whose handle survives transfer between surfaces.
pub fn asset_drag_payload(id: AssetId) -> DragPayload {
    DragPayload {
        effect: DragEffect::Link,
        ..DragPayload::new(ASSET_DRAG, id.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetInfo {
    pub id: AssetId,
    /// Stable string stored by `FieldKind::Asset`. The empty string denotes a cleared field.
    pub reference: SmolStr,
    pub name: SmolStr,
    pub asset_type: SmolStr,
}

#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum AssetCatalogError {
    #[error("duplicate project asset ID {0:?}")]
    DuplicateId(AssetId),
    #[error("duplicate project asset reference `{0}`")]
    DuplicateReference(SmolStr),
    #[error("asset references must be nonempty")]
    EmptyReference,
}

/// Host-supplied inventory for one project. Removing an entry immediately invalidates its picks
/// and drag handles, including actions queued while the entry was present.
#[derive(Debug, Default)]
pub struct AssetCatalog {
    assets: BTreeMap<AssetId, CatalogEntry>,
    references: HashMap<SmolStr, AssetId>,
}

#[derive(Debug)]
struct CatalogEntry {
    info: AssetInfo,
    search: [String; 3],
    row: UiValue,
}

impl From<AssetInfo> for CatalogEntry {
    fn from(info: AssetInfo) -> Self {
        let search =
            [&info.name, &info.reference, &info.asset_type].map(|text| text.to_lowercase());
        let row = UiValue::Object(Arc::new(
            [
                ("id".into(), info.id.0.to_string().into()),
                (
                    "label".into(),
                    format!("{} · {}", info.name, info.asset_type).into(),
                ),
            ]
            .into(),
        ));
        Self { info, search, row }
    }
}

impl AssetCatalog {
    pub fn new(assets: impl IntoIterator<Item = AssetInfo>) -> Result<Self, AssetCatalogError> {
        let mut catalog = Self::default();
        for asset in assets {
            catalog.insert(asset)?;
        }
        Ok(catalog)
    }

    pub fn get(&self, id: AssetId) -> Option<&AssetInfo> {
        self.assets.get(&id).map(|entry| &entry.info)
    }

    pub fn by_reference(&self, reference: &str) -> Option<&AssetInfo> {
        self.get(*self.references.get(reference)?)
    }

    pub fn insert(&mut self, asset: AssetInfo) -> Result<(), AssetCatalogError> {
        if asset.reference.is_empty() {
            return Err(AssetCatalogError::EmptyReference);
        }
        if self.assets.contains_key(&asset.id) {
            return Err(AssetCatalogError::DuplicateId(asset.id));
        }
        if self.references.contains_key(&asset.reference) {
            return Err(AssetCatalogError::DuplicateReference(asset.reference));
        }
        self.references.insert(asset.reference.clone(), asset.id);
        self.assets.insert(asset.id, asset.into());
        Ok(())
    }

    pub fn remove(&mut self, id: AssetId) -> Option<AssetInfo> {
        let asset = self.assets.remove(&id)?.info;
        self.references.remove(&asset.reference);
        Some(asset)
    }

    /// Matches accepted types and a case-insensitive substring of the name, reference or type.
    /// Results are ordered by project ID.
    pub fn query<'a>(
        &'a self,
        field: &'a FieldKind,
        query: &str,
    ) -> impl Iterator<Item = &'a AssetInfo> + 'a {
        self.matches(field, query).map(|asset| &asset.info)
    }

    fn matches<'a>(
        &'a self,
        field: &'a FieldKind,
        query: &str,
    ) -> impl Iterator<Item = &'a CatalogEntry> + 'a {
        let query = query.trim().to_lowercase();
        self.assets.values().filter(move |asset| {
            field.accepts_asset_type(&asset.info.asset_type)
                && (query.is_empty() || asset.search.iter().any(|text| text.contains(&query)))
        })
    }
}

/// A discrete assignment proposed by a picker, a drag, or the clear control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetAssignment {
    Set(AssetId),
    Clear,
}

/// Adapts the typed project catalog to a Studio picker's authored row model and actions.
#[derive(Debug)]
pub struct AssetPicker;

impl AssetPicker {
    /// Builds the data model for the popover's virtual tree. Keys are decimal strings so that
    /// the entire range of `u64` project handles survives `UiValue` and authored row keys.
    pub fn rows(catalog: &AssetCatalog, field: &FieldKind, query: &str) -> UiValue {
        UiValue::List(
            catalog
                .matches(field, query)
                .map(|asset| asset.row.clone())
                .collect(),
        )
    }

    /// Decodes the official template's row activation and clear actions.
    pub fn assignment(store: &DataStore, action: &UiAction) -> Option<AssetAssignment> {
        let UiAction::Trigger {
            action, payload, ..
        } = action
        else {
            return None;
        };
        match store.action_interner().resolve(*action)? {
            ASSET_CLEAR_ACTION => Some(AssetAssignment::Clear),
            ASSET_PICK_ACTION => Some(AssetAssignment::Set(AssetId(
                payload.as_ref()?.as_str()?.parse().ok()?,
            ))),
            _ => None,
        }
    }

    /// Resolves a proposed assignment using the current catalog and reflected type filter.
    pub fn reference<'a>(
        catalog: &'a AssetCatalog,
        field: &FieldKind,
        assignment: AssetAssignment,
    ) -> Option<&'a str> {
        if !matches!(field, FieldKind::Asset { .. }) {
            return None;
        }
        match assignment {
            AssetAssignment::Clear => Some(""),
            AssetAssignment::Set(id) => {
                let asset = catalog.get(id)?;
                field
                    .accepts_asset_type(&asset.asset_type)
                    .then_some(asset.reference.as_str())
            }
        }
    }
}
