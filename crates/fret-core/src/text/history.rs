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
struct Edit {
    start: usize,
    removed: EditBuffer,
    inserted: EditBuffer,
}

impl Edit {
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

    fn replay(&self, direction: HistoryDirection, draft: &str) -> Option<EditBuffer> {
        let (expected, inserted) = match direction {
            HistoryDirection::Undo => (&self.inserted, &self.removed),
            HistoryDirection::Redo => (&self.removed, &self.inserted),
        };
        let range = self.start..self.start.checked_add(expected.len())?;
        if draft.get(range.clone())? != expected.as_str() {
            return None;
        }
        EditBuffer::replacement(draft, range, inserted)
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
        let mut draft = None;
        let mut apply = |edit: &Edit| {
            draft = Some(edit.replay(direction, draft.as_deref().unwrap_or(original))?);
            Some(())
        };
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
        Some((draft?, selection))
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
        start: usize,
        removed: &str,
        inserted: &str,
        selection: [EditSelection; 2],
        kind: EditKind,
    ) -> bool {
        if removed == inserted {
            self.stop_coalescing();
            return false;
        }
        let bytes = removed.len() + inserted.len();
        self.bytes -= self
            .edits
            .drain(self.applied..)
            .map(|transaction| transaction.bytes)
            .sum::<usize>();
        let edit = || Edit {
            start,
            removed: removed.into(),
            inserted: inserted.into(),
        };
        let [before, after] = selection;
        let explicit = self.explicit.as_ref().is_some_and(|group| group.recorded);
        let coalesce = self.group == Some(kind);
        let appended = self.edits.back_mut().is_some_and(|transaction| {
            let previous = transaction
                .following
                .last_mut()
                .unwrap_or(&mut transaction.first);
            let merged = coalesce
                && transaction.after == before
                && previous.byte_len() + bytes <= MAX_BYTES
                && previous.coalesce(kind, start, removed, inserted);
            if !merged && !explicit {
                return false;
            }
            if !merged {
                transaction.following.push(edit());
            }
            transaction.after = after;
            transaction.bytes += bytes;
            true
        });
        if !appended {
            self.edits.push_back(Transaction {
                first: edit(),
                following: Vec::new(),
                before,
                after,
                bytes,
            });
        }
        self.bytes += bytes;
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
        assert!(history.record(2, "字", "😀", [before, after], EditKind::Typing));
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
        assert!(history.record(0, "a", "é", [caret; 2], EditKind::Isolated));
        assert!(history.record(2, "b", "字", [caret; 2], EditKind::Isolated));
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
}
