use std::collections::{HashSet, VecDeque};

use fret_base::WriteRejection;
use fret_core::input::ContextDomain;
use fret_data::{
    UiReflect, UiValue,
    reflect::{KeyframeAddress, ReflectedWrite},
};
use smol_str::{SmolStr, format_smolstr};

/// Stable within the document. The host must retire an ID before reusing its storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TargetId(pub u64);

/// Stable across all documents presented by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DocumentId(pub u64);

impl DocumentId {
    /// The scoped command domain shared by the document and its pinned inspectors.
    pub fn context_domain(self) -> ContextDomain {
        ContextDomain(format_smolstr!("document.{}", self.0))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TargetRef {
    pub document: DocumentId,
    pub target: TargetId,
}

/// Resolves stable handles independently of the selection. Closing a document retires its handles.
pub trait InspectorTargets {
    fn resolve(&self, target: TargetRef) -> Option<&dyn UiReflect>;
    fn resolve_mut(&mut self, target: TargetRef) -> Option<&mut dyn UiReflect>;
}

/// The part of a reflected field owned by an edit. `Override(None)` inherits the live base value.
#[derive(Debug, Clone, PartialEq)]
pub enum EditValue {
    Field(UiValue),
    Override(Option<UiValue>),
    Keyframe {
        address: KeyframeAddress,
        value: Option<UiValue>,
    },
}

impl EditValue {
    fn same_location(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Field(_), Self::Field(_)) | (Self::Override(_), Self::Override(_)) => true,
            (Self::Keyframe { address, .. }, Self::Keyframe { address: other, .. }) => {
                address == other
            }
            _ => false,
        }
    }

    fn read_like(&self, object: &dyn UiReflect, path: &str) -> Option<Self> {
        match self {
            Self::Field(_) => object.get_field(path).map(Self::Field),
            Self::Override(_) => object.field_override(path).map(Self::Override),
            Self::Keyframe { address, .. } => {
                object
                    .field_keyframe_at(path, *address)
                    .map(|value| Self::Keyframe {
                        address: *address,
                        value,
                    })
            }
        }
    }

    fn write_spec(&self) -> ReflectedWrite<'_> {
        match self {
            Self::Field(value) => ReflectedWrite::SetField(value),
            Self::Override(value) => ReflectedWrite::SetOverride(value.as_ref()),
            Self::Keyframe { address, value } => {
                ReflectedWrite::SetKeyframeAt(*address, value.as_ref())
            }
        }
    }

    fn apply(&self, object: &mut dyn UiReflect, path: &str) -> Result<(), WriteRejection> {
        let accepted = match self {
            Self::Field(value) => {
                return object
                    .try_set_field(path, value.clone())
                    .map_err(|issue| WriteRejection {
                        code: issue.code,
                        message: issue.message,
                    });
            }
            Self::Override(value) => object.set_field_override(path, value.clone()),
            Self::Keyframe { address, value } => {
                object.set_field_keyframe_at(path, *address, value.clone())
            }
        };
        accepted.then_some(()).ok_or_else(|| {
            rejection(
                "field.rejected",
                format_smolstr!("Write rejected for {path}"),
            )
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TargetEdit {
    pub target: TargetRef,
    pub before: EditValue,
    pub after: EditValue,
}

/// One gesture or command against a captured set of targets. Each keyframe change carries
/// its captured address through commit and history replay.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentEdit {
    pub label: SmolStr,
    pub path: SmolStr,
    pub changes: Vec<TargetEdit>,
}

impl DocumentEdit {
    pub fn reversed(&self) -> Self {
        Self {
            label: self.label.clone(),
            path: self.path.clone(),
            changes: self
                .changes
                .iter()
                .rev()
                .map(|change| TargetEdit {
                    target: change.target,
                    before: change.after.clone(),
                    after: change.before.clone(),
                })
                .collect(),
        }
    }
}

/// The canonical applied edit. An empty change list represents a successful no-op.
#[derive(Debug, Clone, PartialEq)]
pub struct EditReceipt {
    pub applied: DocumentEdit,
}

pub trait TransactionSink {
    /// Applies an edit atomically, validating target liveness and the expected `before` values.
    /// The receipt carries canonical values for undo. A rejection leaves the caller's draft live.
    fn apply(&mut self, edit: DocumentEdit) -> Result<EditReceipt, WriteRejection>;
}

/// A reflection-backed sink for hosts whose object setters can replay accepted values.
/// Hosts with atomic document transactions can implement [`TransactionSink`] directly.
pub struct ReflectedSink<'a>(pub &'a mut dyn InspectorTargets);

impl std::fmt::Debug for ReflectedSink<'_> {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.debug_struct("ReflectedSink").finish_non_exhaustive()
    }
}

impl TransactionSink for ReflectedSink<'_> {
    fn apply(&mut self, mut edit: DocumentEdit) -> Result<EditReceipt, WriteRejection> {
        let path = edit.path.as_str();
        let mut seen = HashSet::with_capacity(edit.changes.len());
        for change in &edit.changes {
            if !seen.insert(change.target) || !change.before.same_location(&change.after) {
                return Err(rejection("edit.invalid", "Invalid document edit"));
            }
            let object = self
                .0
                .resolve(change.target)
                .ok_or_else(target_unavailable)?;
            if change.before.read_like(object, path).as_ref() != Some(&change.before) {
                return Err(rejection(
                    "edit.conflict",
                    "The field changed during the edit",
                ));
            }
            if change.before != change.after && !change.after.write_spec().preflight(object, path) {
                return Err(rejection(
                    "field.rejected",
                    object.read_only_reason(path).unwrap_or_else(|| {
                        format_smolstr!("The field does not accept this edit: {path}")
                    }),
                ));
            }
        }

        let mut canonical = Vec::<TargetEdit>::with_capacity(edit.changes.len());
        for mut change in std::mem::take(&mut edit.changes) {
            if change.before == change.after {
                continue;
            }
            let mut written = false;
            let result = self
                .0
                .resolve_mut(change.target)
                .ok_or_else(target_unavailable)
                .and_then(|object| {
                    if change.before.read_like(object, path).as_ref() != Some(&change.before) {
                        return Err(rejection(
                            "edit.conflict",
                            "The field changed during the edit",
                        ));
                    }
                    change.after.apply(object, path)?;
                    written = true;
                    change.after.read_like(object, path).ok_or_else(|| {
                        rejection("field.unavailable", "The reflected value is unavailable")
                    })
                });
            match result {
                Ok(after) => {
                    change.after = after;
                    if change.before != change.after {
                        canonical.push(change);
                    }
                }
                Err(issue) => {
                    if written {
                        canonical.push(change);
                    }
                    let mut restored = true;
                    for applied in canonical.iter().rev() {
                        restored &= self.0.resolve_mut(applied.target).is_some_and(|object| {
                            applied.before.apply(object, path).is_ok()
                                && applied.before.read_like(object, path).as_ref()
                                    == Some(&applied.before)
                        });
                    }
                    return Err(if restored {
                        issue
                    } else {
                        rejection(
                            "edit.rollback_failed",
                            format_smolstr!(
                                "{}; some targets could not be restored",
                                issue.message
                            ),
                        )
                    });
                }
            }
        }
        edit.changes = canonical;
        Ok(EditReceipt { applied: edit })
    }
}

/// A bounded history of applied document commands. A host can store its own command type `T`.
#[derive(Debug)]
pub struct EditHistory<T> {
    entries: VecDeque<T>,
    cursor: usize,
    capacity: usize,
}

impl<T> Default for EditHistory<T> {
    fn default() -> Self {
        Self::new(128)
    }
}

impl<T> EditHistory<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            cursor: 0,
            capacity,
        }
    }

    pub fn undo_entry(&self) -> Option<&T> {
        self.entries.get(self.cursor.checked_sub(1)?)
    }

    pub fn redo_entry(&self) -> Option<&T> {
        self.entries.get(self.cursor)
    }

    pub fn push(&mut self, edit: T) {
        self.entries.truncate(self.cursor);
        if self.capacity != 0 {
            if self.entries.len() == self.capacity {
                self.entries.pop_front();
            }
            self.entries.push_back(edit);
            self.cursor = self.entries.len();
        }
    }

    pub fn undo<E>(&mut self, replay: impl FnOnce(&T) -> Result<(), E>) -> Result<bool, E> {
        let Some(edit) = self.undo_entry() else {
            return Ok(false);
        };
        replay(edit)?;
        self.cursor -= 1;
        Ok(true)
    }

    pub fn redo<E>(&mut self, replay: impl FnOnce(&T) -> Result<(), E>) -> Result<bool, E> {
        let Some(edit) = self.redo_entry() else {
            return Ok(false);
        };
        replay(edit)?;
        self.cursor += 1;
        Ok(true)
    }

    /// Wraps the host's applying sink and records only successful, nonempty canonical edits.
    pub fn recording<'a>(&'a mut self, sink: &'a mut dyn TransactionSink) -> HistorySink<'a, T> {
        HistorySink {
            history: self,
            sink,
        }
    }
}

pub struct HistorySink<'a, T> {
    history: &'a mut EditHistory<T>,
    sink: &'a mut dyn TransactionSink,
}

impl<T> std::fmt::Debug for HistorySink<'_, T> {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.debug_struct("HistorySink").finish_non_exhaustive()
    }
}

impl<T: From<DocumentEdit>> TransactionSink for HistorySink<'_, T> {
    fn apply(&mut self, edit: DocumentEdit) -> Result<EditReceipt, WriteRejection> {
        let receipt = self.sink.apply(edit)?;
        if !receipt.applied.changes.is_empty() {
            self.history.push(receipt.applied.clone().into());
        }
        Ok(receipt)
    }
}

pub(crate) fn rejection(code: &str, message: impl Into<SmolStr>) -> WriteRejection {
    WriteRejection {
        code: code.into(),
        message: message.into(),
    }
}

pub(crate) fn target_unavailable() -> WriteRejection {
    rejection("target.unavailable", "The target or document is closed")
}
