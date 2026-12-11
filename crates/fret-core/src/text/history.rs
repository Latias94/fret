use std::{collections::VecDeque, ops::Range};

use super::{buffer::EditBuffer, edit::is_grapheme_boundary};
use crate::input::{KeyStroke, ShortcutPlatform};
use parley::Affinity;

const MAX_ENTRIES: usize = 128;
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EditSelection {
    pub(super) bytes: [usize; 2],
    pub(super) affinity: [Affinity; 2],
}

impl EditSelection {
    pub(super) fn at(byte: usize) -> Self {
        Self {
            bytes: [byte; 2],
            affinity: [Affinity::Downstream; 2],
        }
    }

    pub(super) fn range(self) -> Range<usize> {
        let [anchor, focus] = self.bytes;
        anchor.min(focus)..anchor.max(focus)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditKind {
    Typing,
    Backspace,
    Delete,
    Isolated,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum HistoryDirection {
    Undo,
    Redo,
}

impl HistoryDirection {
    pub(super) fn from_stroke(stroke: &KeyStroke, platform: ShortcutPlatform) -> Option<Self> {
        if !platform.is_primary(stroke.modifiers) {
            return None;
        }
        if stroke.matches_letter(b'z') {
            Some(if stroke.modifiers.shift {
                Self::Redo
            } else {
                Self::Undo
            })
        } else if platform == ShortcutPlatform::Control
            && !stroke.modifiers.shift
            && stroke.matches_letter(b'y')
        {
            Some(Self::Redo)
        } else {
            None
        }
    }
}

#[derive(Debug)]
pub(super) struct Edit {
    start: usize,
    removed: EditBuffer,
    inserted: EditBuffer,
}

impl Edit {
    pub(super) fn new(start: usize, removed: impl Into<EditBuffer>, inserted: &str) -> Self {
        Self {
            start,
            removed: removed.into(),
            inserted: inserted.into(),
        }
    }

    fn byte_len(&self) -> usize {
        self.removed.len() + self.inserted.len()
    }

    fn coalesce(&mut self, kind: EditKind, start: usize, removed: &str, inserted: &str) -> bool {
        match kind {
            EditKind::Typing if removed.is_empty() && start == self.start + self.inserted.len() => {
                self.inserted.append(inserted);
            }
            EditKind::Backspace if start + removed.len() == self.start => {
                self.removed.prepend(removed);
                self.start = start;
            }
            EditKind::Delete if start == self.start => self.removed.append(removed),
            _ => return false,
        }
        true
    }

    fn replay(&self, direction: HistoryDirection, draft: &mut EditBuffer) -> Option<()> {
        let (expected, inserted) = match direction {
            HistoryDirection::Undo => (&self.inserted, &self.removed),
            HistoryDirection::Redo => (&self.removed, &self.inserted),
        };
        let range = self.start..self.start.checked_add(expected.len())?;
        if draft.get(range.clone())? != expected.as_str() {
            return None;
        }
        draft.replace(range, inserted);
        Some(())
    }
}

#[derive(Debug)]
struct Transaction {
    first: Edit,
    following: Vec<Edit>,
    before: EditSelection,
    after: EditSelection,
    bytes: usize,
}

impl Transaction {
    fn replay(
        &self,
        direction: HistoryDirection,
        original: &str,
    ) -> Option<(EditBuffer, EditSelection)> {
        let mut draft = EditBuffer::from(original);
        let mut apply = |edit: &Edit| edit.replay(direction, &mut draft);
        let selection = match direction {
            HistoryDirection::Undo => {
                self.following.iter().rev().try_for_each(&mut apply)?;
                apply(&self.first)?;
                self.before
            }
            HistoryDirection::Redo => {
                apply(&self.first)?;
                self.following.iter().try_for_each(apply)?;
                self.after
            }
        };
        Some((draft, selection))
    }

    fn compact(&mut self, draft: &str) -> Option<()> {
        let (before, _) = self.replay(HistoryDirection::Undo, draft)?;
        // Byte offsets come from whole scalars so the compact edit can replay both ways.
        fn matching_bytes(pairs: impl Iterator<Item = (char, char)>) -> usize {
            pairs
                .take_while(|(a, b)| a == b)
                .map(|(ch, _)| ch.len_utf8())
                .sum::<usize>()
        }
        let start = matching_bytes(before.chars().zip(draft.chars()));
        let tail = matching_bytes(
            before[start..]
                .chars()
                .rev()
                .zip(draft[start..].chars().rev()),
        );
        self.first = Edit::new(
            start,
            &before[start..before.len() - tail],
            &draft[start..draft.len() - tail],
        );
        self.following = Vec::new();
        self.bytes = self.first.byte_len();
        Some(())
    }
}

#[derive(Debug)]
struct UndoGroup {
    depth: usize,
    recorded: bool,
}

#[derive(Debug, Default)]
pub(super) struct EditHistory {
    edits: VecDeque<Transaction>,
    applied: usize,
    bytes: usize,
    group: Option<EditKind>,
    explicit: Option<UndoGroup>,
}

impl EditHistory {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn stop_coalescing(&mut self) {
        self.group = None;
    }

    pub(super) fn finish_groups(&mut self) {
        self.stop_coalescing();
        self.explicit = None;
    }

    pub(super) fn begin_group(&mut self) -> bool {
        let group = self.explicit.get_or_insert(UndoGroup {
            depth: 0,
            recorded: false,
        });
        let Some(depth) = group.depth.checked_add(1) else {
            return false;
        };
        group.depth = depth;
        self.stop_coalescing();
        true
    }

    pub(super) fn end_group(&mut self) -> bool {
        let Some(group) = &mut self.explicit else {
            return false;
        };
        group.depth -= 1;
        if group.depth == 0 {
            self.finish_groups();
        }
        true
    }

    pub(super) fn record(
        &mut self,
        edit: Edit,
        selection: [EditSelection; 2],
        kind: EditKind,
        draft: &str,
    ) -> bool {
        if edit.removed == edit.inserted {
            self.stop_coalescing();
            return false;
        }
        let bytes = edit.byte_len();
        self.bytes -= self
            .edits
            .drain(self.applied..)
            .map(|transaction| transaction.bytes)
            .sum::<usize>();
        let [before, after] = selection;
        let explicit = self.explicit.as_ref().is_some_and(|group| group.recorded);
        let coalesce = self.group == Some(kind);
        let mut edit = Some(edit);
        if let Some(transaction) = self.edits.back_mut() {
            let old_bytes = transaction.bytes;
            let previous = transaction
                .following
                .last_mut()
                .unwrap_or(&mut transaction.first);
            let merged = coalesce
                && transaction.after == before
                && previous.byte_len() + bytes <= MAX_BYTES
                && edit.as_ref().is_some_and(|edit| {
                    previous.coalesce(kind, edit.start, &edit.removed, &edit.inserted)
                });
            if merged {
                transaction.bytes += bytes;
                transaction.after = after;
                edit = None;
            } else if explicit && let Some(edit) = edit.take() {
                transaction.following.push(edit);
                transaction.bytes += bytes + size_of::<Edit>();
                transaction.after = after;
            }
            if !transaction.following.is_empty() && transaction.bytes > MAX_BYTES {
                transaction.compact(draft);
            }
            self.bytes = self.bytes - old_bytes + transaction.bytes;
        }
        if let Some(edit) = edit {
            self.edits.push_back(Transaction {
                first: edit,
                following: Vec::new(),
                before,
                after,
                bytes,
            });
            self.bytes += bytes;
        }
        // A large paste or programmatic transaction is still the next undo step.
        while self.edits.len() > MAX_ENTRIES || self.edits.len() > 1 && self.bytes > MAX_BYTES {
            if let Some(oldest) = self.edits.pop_front() {
                self.bytes -= oldest.bytes;
            }
        }
        self.applied = self.edits.len();
        if let Some(group) = &mut self.explicit {
            group.recorded = true;
        }
        self.group = (kind != EditKind::Isolated).then_some(kind);
        true
    }

    pub(super) fn step(
        &mut self,
        direction: HistoryDirection,
        draft: &str,
    ) -> Option<(EditBuffer, EditSelection)> {
        // The cursor selects the adjacent edit on the branch. An authoritative write
        // clears the branch and a new edit drains the redo tail.
        let (index, applied) = match direction {
            HistoryDirection::Undo => {
                let index = self.applied.checked_sub(1)?;
                (index, index)
            }
            HistoryDirection::Redo => (self.applied, self.applied.checked_add(1)?),
        };
        let (draft, selection) = self.edits.get(index)?.replay(direction, draft)?;
        if !selection
            .bytes
            .into_iter()
            .all(|byte| is_grapheme_boundary(&draft, byte))
        {
            return None;
        }
        self.applied = applied;
        self.finish_groups();
        Some((draft, selection))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_history_steps_leave_cursor_and_group_untouched() {
        use HistoryDirection::{Redo, Undo};
        let mut history = EditHistory::default();
        let before = EditSelection::at(2);
        let after = EditSelection::at(6);
        assert!(history.record(
            Edit::new(2, "字", "😀"),
            [before, after],
            EditKind::Typing,
            "é😀"
        ));
        for draft in ["é", "a界xy", "é😃"] {
            assert!(history.step(Undo, draft).is_none(), "{draft:?}");
            assert_eq!(history.applied, 1);
            assert_eq!(history.group, Some(EditKind::Typing));
        }
        assert_eq!(history.step(Undo, "é😀"), Some(("é字".into(), before)));
        for draft in ["e", "a界x", "é界"] {
            assert!(history.step(Redo, draft).is_none(), "{draft:?}");
            assert_eq!(history.applied, 0);
        }
        assert_eq!(history.step(Redo, "é字"), Some(("é😀".into(), after)));
    }

    #[test]
    fn replay_validates_the_entire_group_before_advancing_history() {
        let mut history = EditHistory::default();
        let caret = EditSelection::at(0);
        assert!(history.begin_group());
        assert!(history.record(Edit::new(0, "a", "é"), [caret; 2], EditKind::Isolated, "éb"));
        assert!(history.record(
            Edit::new(2, "b", "字"),
            [caret; 2],
            EditKind::Isolated,
            "é字"
        ));
        assert!(history.end_group());
        assert!(history.step(HistoryDirection::Undo, "û字").is_none());
        assert_eq!(history.applied, 1);
        assert_eq!(
            history.step(HistoryDirection::Undo, "é字"),
            Some(("ab".into(), caret))
        );
        assert!(history.step(HistoryDirection::Redo, "ax").is_none());
        assert_eq!(history.applied, 0);
        assert_eq!(
            history.step(HistoryDirection::Redo, "ab"),
            Some(("é字".into(), caret))
        );
    }

    #[test]
    fn replay_of_many_equal_length_edits_copies_the_document_only_once_per_step() {
        let before = "a".repeat(64 * 1024);
        let after = format!("{}{}", "b".repeat(256), &before[256..]);
        let mut history = EditHistory::default();
        let caret = EditSelection::at(0);
        assert!(history.begin_group());
        for start in 0..256 {
            assert!(history.record(
                Edit::new(start, "a", "b"),
                [caret; 2],
                EditKind::Isolated,
                ""
            ));
        }
        assert!(history.end_group());
        for (direction, source, expected) in [
            (HistoryDirection::Undo, &after, &before),
            (HistoryDirection::Redo, &before, &after),
        ] {
            let allocation = allocation_counter::measure(|| {
                let (draft, selection) = history.step(direction, source).unwrap();
                assert_eq!(draft.as_str(), expected);
                assert_eq!(selection, caret);
            });
            assert_eq!(allocation.count_total, 2, "{allocation:?}");
            assert!(
                allocation.bytes_total < before.len() as u64 + 128,
                "{allocation:?}"
            );
        }
    }

    #[test]
    fn over_budget_group_compacts_to_the_pre_and_post_images_and_keeps_the_latest_step() {
        let mut history = EditHistory::default();
        let caret = EditSelection::at(1);
        let other = EditSelection::at(4);
        assert!(history.begin_group());
        let large = "漢".repeat(MAX_BYTES / 3);
        let post = format!("a{large}b");
        assert!(history.record(
            Edit::new(1, "é", &large),
            [caret, other],
            EditKind::Isolated,
            &post
        ));
        assert!(history.record(
            Edit::new(1, large.as_str(), "字"),
            [other; 2],
            EditKind::Isolated,
            "a字b"
        ));
        assert!(history.end_group());
        assert_eq!(history.bytes, "é字".len());
        assert!(history.edits[0].following.is_empty());
        assert_eq!(
            history.step(HistoryDirection::Undo, "a字b"),
            Some(("aéb".into(), caret))
        );
        assert_eq!(
            history.step(HistoryDirection::Redo, "aéb"),
            Some(("a字b".into(), other))
        );
    }

    #[test]
    fn compacted_group_with_no_net_text_change_restores_both_selections() {
        let mut history = EditHistory::default();
        let start = EditSelection::at(0);
        let end = EditSelection::at(1);
        let large = "x".repeat(MAX_BYTES);
        assert!(history.begin_group());
        assert!(history.record(
            Edit::new(0, "a", &large),
            [start, end],
            EditKind::Isolated,
            &large
        ));
        assert!(history.record(
            Edit::new(0, large.as_str(), "a"),
            [end; 2],
            EditKind::Isolated,
            "a"
        ));
        assert!(history.end_group());
        assert_eq!(history.bytes, 0);
        assert_eq!(
            history.step(HistoryDirection::Undo, "a"),
            Some(("a".into(), start))
        );
        assert_eq!(
            history.step(HistoryDirection::Redo, "a"),
            Some(("a".into(), end))
        );
    }
}
