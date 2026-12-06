use std::{collections::VecDeque, ops::Range};

use parley::Affinity;
use smol_str::SmolStr;

use super::edit::{is_grapheme_boundary, replacement};
use crate::input::{KeyStroke, ShortcutPlatform};

const MAX_ENTRIES: usize = 64;
const MAX_BYTES: usize = 64 * 1024;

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
    removed: String,
    inserted: String,
    before: EditSelection,
    after: EditSelection,
}

impl Edit {
    fn byte_len(&self) -> usize {
        self.removed.len() + self.inserted.len()
    }

    fn coalesce(
        &mut self,
        kind: EditKind,
        start: usize,
        removed: &str,
        inserted: &str,
        [before, after]: [EditSelection; 2],
    ) -> bool {
        if self.after != before || self.byte_len() + removed.len() + inserted.len() > MAX_BYTES {
            return false;
        }
        match kind {
            EditKind::Typing if removed.is_empty() && start == self.start + self.inserted.len() => {
                self.inserted.push_str(inserted);
            }
            EditKind::Backspace if start + removed.len() == self.start => {
                self.removed.insert_str(0, removed);
                self.start = start;
            }
            EditKind::Delete if start == self.start => self.removed.push_str(removed),
            _ => return false,
        }
        self.after = after;
        true
    }
}

#[derive(Debug, Default)]
pub(super) struct EditHistory {
    edits: VecDeque<Edit>,
    applied: usize,
    bytes: usize,
    group: Option<EditKind>,
}

impl EditHistory {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn stop_coalescing(&mut self) {
        self.group = None;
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
        let bytes = removed.len().saturating_add(inserted.len());
        if bytes > MAX_BYTES {
            self.clear();
            return true;
        }
        self.bytes -= self
            .edits
            .drain(self.applied..)
            .map(|edit| edit.byte_len())
            .sum::<usize>();
        let coalesced = self.group == Some(kind)
            && self
                .edits
                .back_mut()
                .is_some_and(|edit| edit.coalesce(kind, start, removed, inserted, selection));
        if !coalesced {
            if self.edits.len() == MAX_ENTRIES {
                self.evict_oldest();
            }
            let [before, after] = selection;
            self.edits.push_back(Edit {
                start,
                removed: removed.to_owned(),
                inserted: inserted.to_owned(),
                before,
                after,
            });
        }
        self.bytes += bytes;
        while self.bytes > MAX_BYTES {
            self.evict_oldest();
        }
        self.applied = self.edits.len();
        self.group = (kind != EditKind::Isolated).then_some(kind);
        true
    }

    fn evict_oldest(&mut self) {
        if let Some(edit) = self.edits.pop_front() {
            self.bytes -= edit.byte_len();
        }
    }

    pub(super) fn step(
        &mut self,
        direction: HistoryDirection,
        draft: &str,
    ) -> Option<(SmolStr, EditSelection)> {
        // The cursor selects the adjacent edit on the branch. An authoritative write
        // clears the branch and a new edit drains the redo tail.
        let (index, applied) = match direction {
            HistoryDirection::Undo => {
                let index = self.applied.checked_sub(1)?;
                (index, index)
            }
            HistoryDirection::Redo => (self.applied, self.applied.checked_add(1)?),
        };
        let edit = self.edits.get(index)?;
        let (expected, inserted, selection) = match direction {
            HistoryDirection::Undo => (&edit.inserted, &edit.removed, edit.before),
            HistoryDirection::Redo => (&edit.removed, &edit.inserted, edit.after),
        };
        let range = edit.start..edit.start.checked_add(expected.len())?;
        if draft.get(range.clone())? != expected {
            return None;
        }
        let draft = replacement(draft, range, inserted)?;
        if !selection
            .bytes
            .into_iter()
            .all(|byte| is_grapheme_boundary(&draft, byte))
        {
            return None;
        }
        self.applied = applied;
        self.stop_coalescing();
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
}
