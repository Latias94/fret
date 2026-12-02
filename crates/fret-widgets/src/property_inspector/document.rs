use std::{collections::HashMap, sync::Arc};

use fret_core::{UiValue as Value, value::VectorChannel};
use fret_data::{UiReflect, reflect::ReflectedWrite};
use smol_str::SmolStr;
use thiserror::Error;

use crate::asset::{AssetCatalog, AssetId, AssetInfo};

/// Stable identity within one document. An ID must never be reused for a different object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TargetId(pub u64);

/// Resolves document objects independently of which objects the inspector displays.
/// The two lookups must agree on identity and liveness throughout an edit or replay.
pub trait InspectTarget {
    fn resolve(&self, id: TargetId) -> Option<&dyn UiReflect>;
    fn resolve_mut(&mut self, id: TargetId) -> Option<&mut dyn UiReflect>;

    /// Optionally runs a preflighted edit in a document transaction. Call `apply` once and
    /// restore the document snapshot on error. Return `None` without calling `apply` to use
    /// reflected rollback. Report an unsuccessful document rollback as `AtomicRollbackFailed`.
    fn with_atomic_edit(
        &mut self,
        _apply: &mut dyn FnMut(&mut dyn InspectTarget) -> Result<(), InspectorReplayError>,
    ) -> Option<Result<(), InspectorReplayError>> {
        None
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum InspectorReplayError {
    #[error("inspector target {0:?} is missing")]
    MissingTarget(TargetId),
    #[error("inspector target {target:?} rejected a write to `{path}`")]
    Rejected { target: TargetId, path: SmolStr },
    #[error("{cause}; could not restore inspector targets {failed:?}")]
    RollbackFailed {
        #[source]
        cause: Box<Self>,
        failed: Vec<TargetId>,
    },
    #[error("the document could not roll back the inspector transaction")]
    AtomicRollbackFailed,
}

/// One reflected edit over a captured set of document objects. Store it in the document's
/// `EditHistory` directly or as a variant of an application command.
#[derive(Debug, Clone)]
pub struct InspectorEdit {
    path: SmolStr,
    kind: SnapshotKind,
    changes: Vec<TargetChange>,
    assets: Option<Arc<RecordedAssets>>,
}

#[derive(Debug)]
struct RecordedAssets {
    ids: Option<HashMap<SmolStr, AssetId>>,
    counts: HashMap<TargetId, [usize; 2]>,
}

#[derive(Debug, Clone)]
struct TargetChange {
    id: TargetId,
    before: Snapshot,
    after: Snapshot,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Snapshot {
    Field(Value),
    Absent,
    Override(Option<Value>),
    Keyframe(Option<Value>),
}

#[derive(Debug, Clone)]
pub(super) struct FieldState {
    pub value: Value,
    pub local_override: Option<Option<Value>>,
}

impl FieldState {
    pub(super) fn read(object: &dyn UiReflect, path: &str) -> Option<Self> {
        Some(Self {
            value: object.get_field(path)?,
            local_override: object.field_override(path),
        })
    }

    pub(super) fn snapshot(&self) -> Snapshot {
        match &self.local_override {
            Some(value) => Snapshot::Override(value.clone()),
            None => Snapshot::Field(self.value.clone()),
        }
    }

    pub(super) fn same_component(&self, other: &Self, channel: Option<VectorChannel>) -> bool {
        same_value(&self.value, &other.value, channel)
            && match (&self.local_override, &other.local_override) {
                (Some(Some(a)), Some(Some(b))) => same_value(a, b, channel),
                (a, b) => a == b,
            }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum SnapshotKind {
    Field(Option<VectorChannel>),
    Optional,
    Override,
    Keyframe,
}

impl SnapshotKind {
    pub(super) fn read(self, object: &dyn UiReflect, path: &str) -> Option<Snapshot> {
        match self {
            Self::Field(_) | Self::Optional => object
                .field_override(path)
                .map(Snapshot::Override)
                .or_else(|| {
                    if matches!(self, Self::Optional) && !object.is_present(path) {
                        return Some(Snapshot::Absent);
                    }
                    object.get_field(path).map(Snapshot::Field)
                }),
            Self::Override => object.field_override(path).map(Snapshot::Override),
            Self::Keyframe => object.field_keyframe(path).map(Snapshot::Keyframe),
        }
    }

    fn channel(self) -> Option<VectorChannel> {
        match self {
            Self::Field(channel) => channel,
            _ => None,
        }
    }
}

impl Snapshot {
    fn same_component(&self, other: &Self, channel: Option<VectorChannel>) -> bool {
        match (self, other) {
            (Self::Field(a), Self::Field(b))
            | (Self::Override(Some(a)), Self::Override(Some(b))) => same_value(a, b, channel),
            _ => self == other,
        }
    }

    fn matches(&self, object: &dyn UiReflect, path: &str, channel: Option<VectorChannel>) -> bool {
        match self {
            Self::Field(value) => object
                .get_field(path)
                .is_some_and(|current| same_value(&current, value, channel)),
            Self::Absent => !object.is_present(path),
            Self::Override(_) => object
                .field_override(path)
                .is_some_and(|current| self.same_component(&Self::Override(current), channel)),
            Self::Keyframe(value) => object.field_keyframe(path).as_ref() == Some(value),
        }
    }

    fn merge_channel(
        &self,
        object: &dyn UiReflect,
        path: &str,
        channel: Option<VectorChannel>,
    ) -> Self {
        let Some(channel) = channel else {
            return self.clone();
        };
        let merge = |desired: &Value, current: Option<Value>| {
            current
                .filter(|current| {
                    std::mem::discriminant(current) == std::mem::discriminant(desired)
                })
                .and_then(|current| replace(&current, channel, &project(desired, channel)?))
                .unwrap_or_else(|| desired.clone())
        };
        match self {
            Self::Field(value) => Self::Field(merge(value, object.get_field(path))),
            Self::Override(Some(value)) => {
                let current = object
                    .field_override(path)
                    .flatten()
                    .or_else(|| object.get_field(path));
                Self::Override(Some(merge(value, current)))
            }
            _ => self.clone(),
        }
    }

    pub(super) fn restore(
        &self,
        object: &mut dyn UiReflect,
        path: &str,
        channel: Option<VectorChannel>,
    ) -> bool {
        if !self.matches(object, path, channel) {
            self.merge_channel(object, path, channel)
                .apply(object, path);
        }
        self.matches(object, path, channel)
    }

    fn write(&self) -> ReflectedWrite<'_> {
        match self {
            Self::Field(value) => ReflectedWrite::SetField(value),
            Self::Absent => ReflectedWrite::RemoveOptional,
            Self::Override(value) => ReflectedWrite::SetOverride(value.as_ref()),
            Self::Keyframe(value) => ReflectedWrite::SetKeyframe(value.as_ref()),
        }
    }

    fn value(&self) -> Option<&Value> {
        match self {
            Self::Field(value) | Self::Override(Some(value)) | Self::Keyframe(Some(value)) => {
                Some(value)
            }
            _ => None,
        }
    }

    fn apply(self, object: &mut dyn UiReflect, path: &str) -> bool {
        match self {
            Self::Field(value) => object.set_field(path, value),
            Self::Absent => object.set_present(path, false),
            Self::Override(value) => object.set_field_override(path, value),
            Self::Keyframe(value) => object.set_field_keyframe(path, value),
        }
    }
}

impl InspectorEdit {
    pub(super) fn new(
        path: &SmolStr,
        kind: SnapshotKind,
        changes: impl IntoIterator<Item = (TargetId, Snapshot, Snapshot)>,
    ) -> Self {
        Self {
            path: path.clone(),
            kind,
            changes: changes
                .into_iter()
                .map(|(id, before, after)| TargetChange { id, before, after })
                .collect(),
            assets: None,
        }
    }

    pub(super) fn with_recorded_assets(
        mut self,
        targets: &dyn InspectTarget,
        catalog: Option<&AssetCatalog>,
    ) -> Self {
        let mut ids = catalog.map(|_| HashMap::new());
        let mut counts = HashMap::new();
        for change in &self.changes {
            let Some(object) = targets.resolve(change.id) else {
                continue;
            };
            let schema = object.schema();
            let Some(kind) = schema.field_kind(&self.path) else {
                continue;
            };
            let mut references = [0; 2];
            for (count, snapshot) in references.iter_mut().zip([&change.before, &change.after]) {
                if let Some(value) = snapshot.value() {
                    kind.asset_references_match(value, &mut |reference, _| {
                        *count += 1;
                        if let Some((catalog, ids)) = catalog.zip(ids.as_mut())
                            && let Some(asset) = catalog.by_reference(reference)
                        {
                            ids.insert(reference.into(), asset.id);
                        }
                        true
                    });
                }
            }
            if references != [0, 0] {
                counts.insert(change.id, references);
            }
        }
        if !counts.is_empty() {
            self.assets = Some(Arc::new(RecordedAssets { ids, counts }));
        }
        self
    }

    fn resolve_asset<'a>(
        &self,
        catalog: Option<&'a AssetCatalog>,
        reference: &str,
    ) -> Option<&'a AssetInfo> {
        let catalog = catalog?;
        if let Some(ids) = self.assets.as_ref().and_then(|assets| assets.ids.as_ref()) {
            catalog
                .get(*ids.get(reference)?)
                .filter(|asset| asset.reference == reference)
        } else {
            catalog.by_reference(reference)
        }
    }

    pub(super) fn changed(&self) -> bool {
        self.changes
            .iter()
            .any(|change| change.changed(self.kind.channel()))
    }

    /// Undoes a transaction in reverse command order. Use `try_undo` for failure details.
    pub fn undo(edits: &[Self], targets: &mut dyn InspectTarget) -> bool {
        Self::try_undo(edits, targets).is_ok()
    }

    /// Redoes a transaction in command order. Use `try_redo` for failure details.
    pub fn redo(edits: &[Self], targets: &mut dyn InspectTarget) -> bool {
        Self::try_redo(edits, targets).is_ok()
    }

    /// Undoes a transaction and reports a rejected write or rollback failure.
    /// Use [`Self::try_undo_with_assets`] to restore a nonempty asset reference.
    pub fn try_undo(
        edits: &[Self],
        targets: &mut dyn InspectTarget,
    ) -> Result<(), InspectorReplayError> {
        Self::replay(edits, targets, None, false, true)
    }

    /// Redoes a transaction and reports a rejected write or rollback failure.
    /// Use [`Self::try_redo_with_assets`] to restore a nonempty asset reference.
    pub fn try_redo(
        edits: &[Self],
        targets: &mut dyn InspectTarget,
    ) -> Result<(), InspectorReplayError> {
        Self::replay(edits, targets, None, true, true)
    }

    /// Undoes a transaction after validating all restored assets against the live catalog.
    /// Uses captured IDs when available and resolves older string references through the catalog.
    pub fn try_undo_with_assets(
        edits: &[Self],
        targets: &mut dyn InspectTarget,
        catalog: &AssetCatalog,
    ) -> Result<(), InspectorReplayError> {
        Self::replay(edits, targets, Some(catalog), false, true)
    }

    /// Redoes a transaction after validating all restored asset IDs against the live catalog.
    pub fn try_redo_with_assets(
        edits: &[Self],
        targets: &mut dyn InspectTarget,
        catalog: &AssetCatalog,
    ) -> Result<(), InspectorReplayError> {
        Self::replay(edits, targets, Some(catalog), true, true)
    }

    /// An editor request may be canonicalized by the setter. History records the resulting value.
    pub(super) fn apply_request(
        &self,
        targets: &mut dyn InspectTarget,
        catalog: Option<&AssetCatalog>,
    ) -> Result<(), InspectorReplayError> {
        Self::replay(std::slice::from_ref(self), targets, catalog, true, false)
    }

    fn replay(
        edits: &[Self],
        targets: &mut dyn InspectTarget,
        catalog: Option<&AssetCatalog>,
        redo: bool,
        exact: bool,
    ) -> Result<(), InspectorReplayError> {
        let mut has_writes = false;
        for (edit, change) in replay_changes(edits, redo) {
            let id = change.id;
            let object = targets
                .resolve(id)
                .ok_or(InspectorReplayError::MissingTarget(id))?;
            let channel = edit.kind.channel();
            let changed = change.changed(channel);
            if !changed && edit.assets.is_none() {
                continue;
            }
            let mut references = 0;
            let desired = change
                .desired(redo)
                .merge_channel(object, &edit.path, channel);
            let valid =
                desired
                    .write()
                    .preflight_with_assets(object, &edit.path, |reference, kind| {
                        references += 1;
                        edit.resolve_asset(catalog, reference)
                            .is_some_and(|asset| kind.accepts_asset_type(&asset.asset_type))
                    });
            // Refuse to restore recorded references when a schema change hides their asset kind.
            let compatible = edit.assets.as_ref().is_none_or(|assets| {
                let expected = assets
                    .counts
                    .get(&id)
                    .map_or(0, |counts| counts[usize::from(redo)]);
                references == expected
            });
            if !valid || !compatible {
                return Err(edit.rejected(id));
            }
            has_writes |= changed;
        }
        if !has_writes {
            return Ok(());
        }
        if let Some(result) = targets
            .with_atomic_edit(&mut |document| Self::apply(edits, document, redo, exact, false))
        {
            return result;
        }
        Self::apply(edits, targets, redo, exact, true)
    }

    fn apply(
        edits: &[Self],
        targets: &mut dyn InspectTarget,
        redo: bool,
        exact: bool,
        track_rollback: bool,
    ) -> Result<(), InspectorReplayError> {
        let mut applied = Vec::new();
        let result = (|| {
            for (edit, change) in replay_changes(edits, redo) {
                let channel = edit.kind.channel();
                if !change.changed(channel) {
                    continue;
                }
                let id = change.id;
                let desired = change.desired(redo);
                let object = targets
                    .resolve_mut(id)
                    .ok_or(InspectorReplayError::MissingTarget(id))?;
                if desired.matches(object, &edit.path, channel) {
                    continue;
                }
                let current = edit
                    .kind
                    .read(object, &edit.path)
                    .ok_or_else(|| edit.rejected(id))?;
                if track_rollback {
                    applied.push((edit.path.as_str(), id, current));
                }
                if !desired
                    .merge_channel(object, &edit.path, channel)
                    .apply(object, &edit.path)
                {
                    return Err(edit.rejected(id));
                }
                if exact && !desired.matches(object, &edit.path, channel) {
                    return Err(edit.rejected(id));
                }
            }
            Ok(())
        })();
        result.map_err(|cause| Self::rollback(targets, applied.into_iter().rev(), cause))
    }

    fn rejected(&self, target: TargetId) -> InspectorReplayError {
        InspectorReplayError::Rejected {
            target,
            path: self.path.clone(),
        }
    }

    pub(super) fn rollback<'a>(
        targets: &mut dyn InspectTarget,
        snapshots: impl IntoIterator<Item = (&'a str, TargetId, Snapshot)>,
        cause: InspectorReplayError,
    ) -> InspectorReplayError {
        let mut failed = Vec::new();
        for (path, id, snapshot) in snapshots {
            if !targets
                .resolve_mut(id)
                .is_some_and(|object| snapshot.restore(object, path, None))
            {
                failed.push(id);
            }
        }
        if failed.is_empty() {
            cause
        } else {
            InspectorReplayError::RollbackFailed {
                cause: Box::new(cause),
                failed,
            }
        }
    }

    pub(super) fn accepted(
        result: Result<(), InspectorReplayError>,
    ) -> Result<bool, InspectorReplayError> {
        match result {
            Ok(()) => Ok(true),
            Err(InspectorReplayError::MissingTarget(_) | InspectorReplayError::Rejected { .. }) => {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }
}

impl TargetChange {
    fn changed(&self, channel: Option<VectorChannel>) -> bool {
        !self.before.same_component(&self.after, channel)
    }

    fn desired(&self, redo: bool) -> &Snapshot {
        if redo { &self.after } else { &self.before }
    }
}

fn replay_changes(
    edits: &[InspectorEdit],
    redo: bool,
) -> impl Iterator<Item = (&InspectorEdit, &TargetChange)> {
    replay_order(edits, redo)
        .flat_map(move |edit| replay_order(&edit.changes, redo).map(move |change| (edit, change)))
}

fn replay_order<T>(items: &[T], redo: bool) -> impl Iterator<Item = &T> {
    (0..items.len()).map(move |index| {
        let index = if redo { index } else { items.len() - 1 - index };
        &items[index]
    })
}

fn same_value(a: &Value, b: &Value, channel: Option<VectorChannel>) -> bool {
    if let Some(channel) = channel
        && std::mem::discriminant(a) == std::mem::discriminant(b)
        && let (Some(a), Some(b)) = (project(a, channel), project(b, channel))
    {
        return a == b;
    }
    a == b
}

pub(super) fn project(value: &Value, channel: VectorChannel) -> Option<Value> {
    if let Value::Color(color) = value {
        return Some(Value::F64(f64::from(color.to_array()[channel.index()])));
    }
    channel.project(value)
}

pub(super) fn replace(value: &Value, channel: VectorChannel, scalar: &Value) -> Option<Value> {
    if let Value::Color(mut color) = *value {
        let scalar = scalar.as_f64()? as f32;
        if !scalar.is_finite() {
            return None;
        }
        *[&mut color.r, &mut color.g, &mut color.b, &mut color.a][channel.index()] = scalar;
        return Some(Value::Color(color));
    }
    channel.merge(value, scalar)
}
