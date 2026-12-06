use std::collections::{HashSet, VecDeque};

use fret_base::WriteRejection;
pub use fret_core::behaviors::edit_session::TransactionSink;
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

    fn preflight(&self, targets: &dyn InspectorTargets) -> Result<(), WriteRejection> {
        let path = self.path.as_str();
        let mut seen = HashSet::with_capacity(self.changes.len());
        for change in &self.changes {
            if !seen.insert(change.target) || !change.before.same_location(&change.after) {
                return Err(rejection("edit.invalid", "Invalid document edit"));
            }
            let object = targets
                .resolve(change.target)
                .ok_or_else(target_unavailable)?;
            if change.before.read_like(object, path).as_ref() != Some(&change.before) {
                return Err(field_conflict());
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
        Ok(())
    }
}

/// The canonical applied edit. An empty change list represents a successful no-op.
#[derive(Debug, Clone, PartialEq)]
pub struct EditReceipt {
    pub applied: DocumentEdit,
}

/// A Core sink specialized to reflected document edits and their canonical receipt.
pub type DocumentEditSink<'a> =
    dyn TransactionSink<DocumentEdit, Receipt = EditReceipt, Rejection = WriteRejection> + 'a;

/// A reflection-backed sink for hosts whose object setters can replay accepted values.
/// Hosts with atomic document transactions can implement [`TransactionSink`] directly.
pub struct ReflectedSink<'a>(pub &'a mut dyn InspectorTargets);

impl std::fmt::Debug for ReflectedSink<'_> {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.debug_struct("ReflectedSink").finish_non_exhaustive()
    }
}

impl TransactionSink<DocumentEdit> for ReflectedSink<'_> {
    type Receipt = EditReceipt;
    type Rejection = WriteRejection;

    fn apply(&mut self, mut edit: DocumentEdit) -> Result<EditReceipt, WriteRejection> {
        edit.preflight(self.0)?;
        let path = edit.path.as_str();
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
                        return Err(field_conflict());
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

/// How consecutive entries with the same label, merge mode, and save policy combine.
/// Use a shared label for transactions that can replay as a single entry.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum MergeMode {
    #[default]
    Disable,
    /// Keep the first set of commands for undo and the last set for redo. Both sets must
    /// cover the entire merged edit, such as repeated edits to the same fields and targets.
    Ends,
    /// Replay every command, forward for redo and in reverse for undo.
    All,
}

/// One recorded transaction. The history assigns `version` when the entry is pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry<T> {
    pub label: SmolStr,
    pub commands: Vec<T>,
    pub version: u64,
    pub mark_unsaved: bool,
}

impl<T> HistoryEntry<T> {
    pub fn new(
        label: impl Into<SmolStr>,
        commands: impl IntoIterator<Item = T>,
        mark_unsaved: bool,
    ) -> Self {
        Self {
            label: label.into(),
            commands: commands.into_iter().collect(),
            version: 0,
            mark_unsaved,
        }
    }
}

#[derive(Debug)]
struct ReplayEntry<T> {
    undo: HistoryEntry<T>,
    redo: Option<HistoryEntry<T>>,
    merge: MergeMode,
    before: u64,
    after: u64,
}

impl<T> ReplayEntry<T> {
    fn redo(&self) -> &HistoryEntry<T> {
        self.redo.as_ref().unwrap_or(&self.undo)
    }
}

/// Document-owned history of already applied, labeled transactions.
#[derive(Debug)]
pub struct EditHistory<T> {
    entries: VecDeque<ReplayEntry<T>>,
    cursor: usize,
    capacity: usize,
    version: u64,
    saved_version: u64,
    revision: u64,
    saved_revision: u64,
}

impl<T> Default for EditHistory<T> {
    fn default() -> Self {
        Self::new(128)
    }
}

impl<T> EditHistory<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: VecDeque::new(),
            cursor: 0,
            version: 0,
            saved_version: 0,
            revision: 0,
            saved_revision: 0,
        }
    }

    /// Cursor within the retained entries, immediately after the last applied entry.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn undo_len(&self) -> usize {
        self.cursor
    }

    pub fn redo_len(&self) -> usize {
        self.entries.len() - self.cursor
    }

    pub fn undo_entry(&self) -> Option<&HistoryEntry<T>> {
        let index = self.cursor.checked_sub(1)?;
        Some(&self.entries.get(index)?.undo)
    }

    pub fn redo_entry(&self) -> Option<&HistoryEntry<T>> {
        Some(self.entries.get(self.cursor)?.redo())
    }

    pub fn undo_label(&self) -> Option<&str> {
        Some(&self.undo_entry()?.label)
    }

    pub fn redo_label(&self) -> Option<&str> {
        Some(&self.redo_entry()?.label)
    }

    /// Monotonic version of persistent changes, including successful persistent undo and redo.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Version observed the last time the owner saved the document.
    pub fn saved_version(&self) -> u64 {
        self.saved_version
    }

    /// Identity of the current document state, restored by undo and redo.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Identity of the document state captured by the last save.
    pub fn save_revision(&self) -> u64 {
        self.saved_revision
    }

    pub fn mark_saved(&mut self) {
        self.saved_version = self.version;
        self.saved_revision = self.revision;
    }

    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        self.trim();
    }

    /// Discards replayable entries while preserving the current document's save state.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.cursor = 0;
    }

    /// Records an unlabeled persistent transaction and discards the current redo branch.
    pub fn push(&mut self, edit: T) {
        self.push_with("", [edit], MergeMode::Disable, true);
    }

    /// Records commands the owner has already applied. A transient entry (`mark_unsaved ==
    /// false`) remains undoable without changing the document version or dirty state.
    /// A persistent entry never merges across the current save point or a redo branch.
    pub fn push_with(
        &mut self,
        label: impl Into<SmolStr>,
        commands: impl IntoIterator<Item = T>,
        merge_mode: MergeMode,
        mark_unsaved: bool,
    ) {
        self.push_entry(HistoryEntry::new(label, commands, mark_unsaved), merge_mode);
    }

    /// Records an already applied entry, assigning its version from this history.
    pub fn push_entry(&mut self, mut entry: HistoryEntry<T>, merge: MergeMode) {
        if entry.commands.is_empty() {
            return;
        }
        let before = self.revision;
        if entry.mark_unsaved {
            self.version += 1;
            self.revision = self.version;
        }
        entry.version = self.version;
        let at_tip = self.cursor == self.entries.len();
        self.entries.truncate(self.cursor);
        if at_tip
            && merge != MergeMode::Disable
            && (!entry.mark_unsaved || before != self.saved_revision)
            && let Some(previous) = self.entries.back_mut().filter(|previous| {
                previous.undo.label == entry.label
                    && previous.merge == merge
                    && previous.undo.mark_unsaved == entry.mark_unsaved
            })
        {
            previous.undo.version = entry.version;
            match merge {
                MergeMode::Ends => previous.redo = Some(entry),
                MergeMode::All | MergeMode::Disable => {
                    previous.undo.commands.extend(entry.commands)
                }
            }
            previous.after = self.revision;
        } else if self.capacity != 0 {
            self.entries.push_back(ReplayEntry {
                undo: entry,
                merge,
                redo: None,
                before,
                after: self.revision,
            });
            self.cursor += 1;
            self.trim();
        }
    }

    /// Undoes the last group, advancing the history only after a successful application.
    /// Replay commands in reverse order.
    /// Returns `Ok(false)` when there is no entry to undo.
    pub fn try_undo<E>(&mut self, apply: impl FnOnce(&[T]) -> Result<(), E>) -> Result<bool, E> {
        let Some(index) = self.cursor.checked_sub(1) else {
            return Ok(false);
        };
        let entry = &self.entries[index];
        apply(&entry.undo.commands)?;
        self.replay(index, entry.before);
        Ok(true)
    }

    /// Reapplies the last undone group, advancing the history only on success.
    /// Returns `Ok(false)` when there is no entry to redo.
    pub fn try_redo<E>(&mut self, apply: impl FnOnce(&[T]) -> Result<(), E>) -> Result<bool, E> {
        let Some(entry) = self.entries.get(self.cursor) else {
            return Ok(false);
        };
        apply(&entry.redo().commands)?;
        self.replay(self.cursor + 1, entry.after);
        Ok(true)
    }

    fn replay(&mut self, cursor: usize, revision: u64) {
        if self.revision != revision {
            self.version += 1;
            self.revision = revision;
        }
        self.cursor = cursor;
    }

    fn trim(&mut self) {
        let excess = self.entries.len().saturating_sub(self.capacity);
        let applied = excess.min(self.cursor);
        self.entries.drain(..applied);
        self.cursor -= applied;
        self.entries.truncate(self.capacity);
    }

    /// Wraps the host's applying sink and records only successful, nonempty canonical edits.
    pub fn recording<'a>(&'a mut self, sink: &'a mut DocumentEditSink<'a>) -> HistorySink<'a, T> {
        HistorySink {
            history: self,
            sink,
        }
    }
}

pub struct HistorySink<'a, T> {
    history: &'a mut EditHistory<T>,
    sink: &'a mut DocumentEditSink<'a>,
}

impl<T> std::fmt::Debug for HistorySink<'_, T> {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.debug_struct("HistorySink").finish_non_exhaustive()
    }
}

impl<T: From<DocumentEdit>> TransactionSink<DocumentEdit> for HistorySink<'_, T> {
    type Receipt = EditReceipt;
    type Rejection = WriteRejection;

    fn apply(&mut self, edit: DocumentEdit) -> Result<EditReceipt, WriteRejection> {
        let receipt = self.sink.apply(edit)?;
        if !receipt.applied.changes.is_empty() {
            self.history.push_with(
                receipt.applied.label.clone(),
                [receipt.applied.clone().into()],
                MergeMode::Disable,
                true,
            );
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

fn field_conflict() -> WriteRejection {
    rejection("edit.conflict", "The field changed during the edit")
}
