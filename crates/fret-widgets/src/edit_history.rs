//! Bounded undo and redo for grouped editor commands.

use std::collections::VecDeque;

/// A stack of logical transactions, each containing one or more commands.
#[derive(Debug)]
pub struct EditHistory<T> {
    undo: VecDeque<Vec<T>>,
    redo: VecDeque<Vec<T>>,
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
            capacity,
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        }
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        self.trim();
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    /// Records one transaction and discards the current redo branch.
    pub fn push(&mut self, commands: impl IntoIterator<Item = T>) {
        let commands: Vec<_> = commands.into_iter().collect();
        if !commands.is_empty() {
            self.redo.clear();
            if self.capacity != 0 {
                self.undo.push_back(commands);
                self.trim();
            }
        }
    }

    /// Undoes the last group if `apply` succeeds. Apply commands in reverse order as needed.
    pub fn undo(&mut self, apply: impl FnOnce(&[T]) -> bool) -> bool {
        transfer(&mut self.undo, &mut self.redo, apply)
    }

    /// Reapplies the last undone group if `apply` succeeds.
    pub fn redo(&mut self, apply: impl FnOnce(&[T]) -> bool) -> bool {
        transfer(&mut self.redo, &mut self.undo, apply)
    }

    fn trim(&mut self) {
        while self.undo.len() + self.redo.len() > self.capacity {
            if self.undo.pop_front().is_none() {
                self.redo.pop_front();
            }
        }
    }
}

fn transfer<T>(
    from: &mut VecDeque<Vec<T>>,
    to: &mut VecDeque<Vec<T>>,
    apply: impl FnOnce(&[T]) -> bool,
) -> bool {
    if !from.back().is_some_and(|commands| apply(commands)) {
        return false;
    }
    to.extend(from.pop_back());
    true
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
    use super::{EditHistory, TransactionCoalescer};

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
