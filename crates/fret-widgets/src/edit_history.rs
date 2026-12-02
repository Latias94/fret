//! Bounded undo and redo for grouped editor commands.

use std::collections::VecDeque;

use smol_str::SmolStr;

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
    pub fn push(&mut self, commands: impl IntoIterator<Item = T>) {
        self.push_with("", commands, MergeMode::Disable, true);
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

    /// Undoes the last group if `apply` succeeds. Apply commands in reverse order as needed.
    pub fn undo(&mut self, apply: impl FnOnce(&[T]) -> bool) -> bool {
        self.try_undo(|commands| apply(commands).then_some(()).ok_or(()))
            .unwrap_or(false)
    }

    /// Undoes the last group, advancing the history only after a successful application.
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

    /// Reapplies the last undone group if `apply` succeeds.
    pub fn redo(&mut self, apply: impl FnOnce(&[T]) -> bool) -> bool {
        self.try_redo(|commands| apply(commands).then_some(()).ok_or(()))
            .unwrap_or(false)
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
}

/// Baseline and latest applied values for a continuous edit.
#[derive(Debug)]
pub struct Transaction<T> {
    pub before: T,
    pub latest: Option<T>,
}

/// Tracks a single edit through `Begin`, `Live`, and its terminal phase.
#[derive(Debug)]
pub struct TransactionCoalescer<K, T> {
    active: Option<(K, Transaction<T>)>,
}

impl<K, T> Default for TransactionCoalescer<K, T> {
    fn default() -> Self {
        Self { active: None }
    }
}

impl<K: PartialEq, T> TransactionCoalescer<K, T> {
    pub fn owner(&self) -> Option<&K> {
        self.active.as_ref().map(|(owner, _)| owner)
    }

    pub fn get(&self, owner: &K) -> Option<&Transaction<T>> {
        self.active
            .as_ref()
            .filter(|(key, _)| key == owner)
            .map(|(_, active)| active)
    }

    pub(crate) fn get_mut(&mut self, owner: &K) -> Option<&mut Transaction<T>> {
        self.active
            .as_mut()
            .filter(|(key, _)| key == owner)
            .map(|(_, active)| active)
    }

    pub fn begin(&mut self, owner: K, before: T) -> bool {
        if self.active.is_some() {
            return false;
        }
        self.active = Some((
            owner,
            Transaction {
                before,
                latest: None,
            },
        ));
        true
    }

    pub fn live(&mut self, owner: &K, latest: T) {
        if let Some((key, active)) = &mut self.active
            && key == owner
        {
            active.latest = Some(latest);
        }
    }

    /// Closes either terminal phase. The caller chooses whether to commit or apply the baseline.
    pub fn finish(&mut self, owner: &K) -> Option<Transaction<T>> {
        if self.owner() != Some(owner) {
            return None;
        }
        self.active.take().map(|(_, active)| active)
    }
}

#[cfg(test)]
mod tests {
    use super::{EditHistory, HistoryEntry, MergeMode, TransactionCoalescer};

    #[test]
    fn keeps_bounded_groups_and_preserves_history_on_failed_replay() {
        let mut history = EditHistory::new(2);
        history.push([1]);
        history.push([2, 3]);
        history.push([4, 5, 6]);
        assert_eq!(history.undo_len(), 2);
        assert!(!history.undo(|commands| {
            assert_eq!(commands, [4, 5, 6]);
            false
        }));
        assert_eq!(history.undo_len(), 2);
        assert_eq!(history.redo_len(), 0);
        assert!(history.undo(|commands| commands == [4, 5, 6]));
        assert!(history.undo(|commands| commands == [2, 3]));
        assert!(!history.undo(|_| unreachable!()));
        history.set_capacity(1);
        assert!(history.redo(|commands| commands == [2, 3]));
        assert!(history.undo(|commands| commands == [2, 3]));
        history.push([7]);
        assert_eq!(history.redo_len(), 0);
        history.set_capacity(0);
        history.push([8]);
        assert_eq!(history.undo_len(), 0);
    }

    #[test]
    fn merge_modes_keep_the_expected_undo_and_redo_commands() {
        for (mode, undo, redo, len) in [
            (MergeMode::Disable, &[3, 4][..], &[3, 4][..], 2),
            (MergeMode::Ends, &[1, 2][..], &[3, 4][..], 1),
            (MergeMode::All, &[1, 2, 3, 4][..], &[1, 2, 3, 4][..], 1),
        ] {
            let mut history = EditHistory::default();
            history.push_with("Change color", [1, 2], mode, true);
            history.push_entry(HistoryEntry::new("Change color", [3, 4], true), mode);
            assert_eq!(history.undo_len(), len);
            let entry = history.undo_entry().unwrap();
            assert_eq!(entry.label, "Change color");
            assert_eq!(entry.commands, undo);
            assert_eq!(entry.version, 2);
            assert!(entry.mark_unsaved);
            assert!(history.undo(|commands| commands == undo));
            assert_eq!(history.redo_entry().unwrap().commands, redo);
            assert!(history.redo(|commands| commands == redo));
        }
    }

    #[test]
    fn save_revision_survives_transient_replay_and_a_failed_redo() {
        let mut history = EditHistory::default();
        history.push_with("Change value", [1], MergeMode::Ends, true);
        history.mark_saved();
        assert_eq!(history.saved_version(), 1);
        history.push_with("Change value", [2], MergeMode::Ends, true);
        assert_eq!(
            history.undo_len(),
            2,
            "merging must not erase the save point"
        );
        assert!(history.is_dirty());
        assert!(history.undo(|commands| commands == [2]));
        assert!(!history.is_dirty());
        let version = history.version();
        let cursor = history.cursor();
        assert!(!history.redo(|_| false));
        assert_eq!(history.version(), version);
        assert_eq!(history.cursor(), cursor);
        assert_eq!(history.redo_label(), Some("Change value"));
        history.push_with("Select", [3], MergeMode::Disable, false);
        assert!(!history.is_dirty());
        assert_eq!(history.version(), version);
        assert!(history.undo(|commands| commands == [3]));
        assert!(history.redo(|commands| commands == [3]));
        assert!(!history.is_dirty());
        assert_eq!(history.version(), version);
        assert_eq!(history.saved_version(), 1);
    }

    #[test]
    fn coalesces_only_actions_from_the_owner() {
        let mut edits = TransactionCoalescer::default();
        assert!(edits.begin("first", [1, 5]));
        assert!(!edits.begin("second", [2, 6]));
        edits.live(&"second", [3, 7]);
        assert!(edits.get(&"first").unwrap().latest.is_none());
        edits.live(&"first", [4, 8]);
        edits.live(&"first", [5, 9]);
        assert!(edits.finish(&"second").is_none());
        let edit = edits.finish(&"first").unwrap();
        assert_eq!(edit.before, [1, 5]);
        assert_eq!(edit.latest, Some([5, 9]));
        assert!(edits.owner().is_none());
    }
}
