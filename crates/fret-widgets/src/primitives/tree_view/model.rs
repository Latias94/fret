use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use fret_core::{UiValue, behaviors::RowKey, input::DropZone};
use smol_str::SmolStr;

use crate::edit_history::HistoryEntry;

/// An entity in a TreeView model. Input order determines order among siblings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub key: RowKey,
    pub label: SmolStr,
    pub parent: Option<RowKey>,
    pub expanded: bool,
    /// Allows an inside drop even when the row is empty. Rows with children acquire
    /// this capability when linked and retain it when their last child is removed.
    pub accepts_children: bool,
}

impl TreeRow {
    pub fn new(key: impl Into<RowKey>, label: impl Into<SmolStr>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            parent: None,
            expanded: false,
            accepts_children: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TreeModelError {
    #[error(
        "expected tree rows with id, label, optional parent, optional expanded, and optional accepts-children"
    )]
    InvalidRows,
    #[error("duplicate tree row key {0}")]
    DuplicateKey(RowKey),
    #[error("unknown tree row key {0}")]
    MissingKey(RowKey),
    #[error("a tree row cannot be moved under itself or a descendant")]
    Cycle,
    #[error("tree row {0} does not accept children")]
    NotContainer(RowKey),
    #[error("tree sibling index is out of bounds")]
    InvalidIndex,
    #[error("no tree rows to move")]
    EmptyMove,
    #[error("the tree rows are already at the requested destination")]
    UnchangedMove,
    #[error("the tree no longer matches the recorded move")]
    UndoConflict,
}

/// A model-addressed drop that remains valid to inspect after row slots recycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeDrop {
    pub sources: Vec<RowKey>,
    pub target: RowKey,
    pub zone: DropZone,
}

impl TreeDrop {
    /// Reads the payload of the TreeView's authored drop action.
    pub fn from_value(value: &UiValue) -> Option<Self> {
        let fields = value.as_object()?;
        let sources = fields
            .get("sources")?
            .as_list()?
            .iter()
            .map(|value| value.as_str().map(RowKey::new))
            .collect::<Option<_>>()?;
        Some(Self {
            sources,
            target: fields.get("target")?.as_str()?.into(),
            zone: match fields.get("zone")?.as_str()? {
                "inside" => DropZone::Inside,
                "before" => DropZone::Before,
                "after" => DropZone::After,
                _ => return None,
            },
        })
    }

    pub(super) fn into_value(self) -> UiValue {
        let zone = match self.zone {
            DropZone::Inside => "inside",
            DropZone::Before => "before",
            DropZone::After => "after",
        };
        UiValue::Object(Arc::new(BTreeMap::from([
            (
                "sources".into(),
                UiValue::List(self.sources.iter().map(|key| key.as_str().into()).collect()),
            ),
            ("target".into(), self.target.as_str().into()),
            ("zone".into(), zone.into()),
        ])))
    }
}

/// The original sibling positions of a single multi-row reparent operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeReparent {
    original: Vec<Placement>,
    parent: Option<RowKey>,
    index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Placement {
    key: RowKey,
    parent: Option<RowKey>,
    index: usize,
}

#[derive(Debug)]
struct Entry {
    row: TreeRow,
    requested_expanded: bool,
    children: Vec<RowKey>,
    sibling: usize,
    level: usize,
    visible: Option<usize>,
}

impl Entry {
    fn new(row: TreeRow) -> Self {
        Self {
            requested_expanded: row.expanded,
            row,
            children: Vec::new(),
            sibling: 0,
            level: 0,
            visible: None,
        }
    }
}

/// Ordered model hierarchy and visible preorder for a virtualized TreeView.
#[derive(Debug)]
pub struct TreeModel {
    entries: HashMap<RowKey, Entry>,
    roots: Vec<RowKey>,
    visible: Vec<RowKey>,
    expanded: HashSet<RowKey>,
    pub(super) revision: u64,
    pub(super) membership_revision: u64,
}

impl Default for TreeModel {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            roots: Vec::new(),
            visible: Vec::new(),
            expanded: HashSet::new(),
            revision: 0,
            membership_revision: next_membership_revision(),
        }
    }
}

impl TreeModel {
    /// Builds a forest from flat rows, including rows whose parent appears later in the input.
    pub fn new(rows: impl IntoIterator<Item = TreeRow>) -> Result<Self, TreeModelError> {
        let mut model = Self::default();
        let mut order = Vec::new();
        for row in rows {
            let key = row.key.clone();
            if row.expanded {
                model.expanded.insert(key.clone());
            }
            if model.entries.insert(key.clone(), Entry::new(row)).is_some() {
                return Err(TreeModelError::DuplicateKey(key));
            }
            order.push(key);
        }
        for key in order {
            let parent = model.entries[&key].row.parent.clone();
            let siblings = if let Some(parent) = parent {
                let entry = model
                    .entries
                    .get_mut(&parent)
                    .ok_or(TreeModelError::MissingKey(parent))?;
                entry.row.accepts_children = true;
                &mut entry.children
            } else {
                &mut model.roots
            };
            let sibling = siblings.len();
            siblings.push(key.clone());
            model.entry_mut(&key).sibling = sibling;
        }

        let mut pending = Vec::new();
        let mut visited = 0;
        pending.extend(model.roots.iter().rev().map(|key| (key.clone(), 0, true)));
        while let Some((key, level, visible)) = pending.pop() {
            let entry = model.entries.get_mut(&key).expect("linked model row");
            visited += 1;
            entry.level = level;
            if visible {
                entry.visible = Some(model.visible.len());
                model.visible.push(key);
            }
            pending.extend(
                entry
                    .children
                    .iter()
                    .rev()
                    .map(|child| (child.clone(), level + 1, visible && entry.row.expanded)),
            );
        }
        if visited != model.entries.len() {
            return Err(TreeModelError::Cycle);
        }
        Ok(model)
    }

    /// Reads authored rows with string `id`, string `label`, an optional `parent` ID,
    /// and optional booleans `expanded` and `accepts-children`.
    /// Null represents an empty model or a root parent.
    pub fn from_value(value: &UiValue) -> Result<Self, TreeModelError> {
        Self::from_value_with_state(value, None)
    }

    pub(super) fn from_value_with_state(
        value: &UiValue,
        previous: Option<&Self>,
    ) -> Result<Self, TreeModelError> {
        if *value == UiValue::Null {
            return Ok(Self::default());
        }
        let values = value.as_list().ok_or(TreeModelError::InvalidRows)?;
        let rows = values
            .iter()
            .map(|value| {
                let fields = value.as_object()?;
                let key = fields.get("id")?.as_str()?;
                Some(TreeRow {
                    key: key.into(),
                    label: fields.get("label")?.as_str()?.into(),
                    parent: match fields.get("parent") {
                        None | Some(UiValue::Null) => None,
                        Some(parent) => Some(parent.as_str()?.into()),
                    },
                    expanded: match fields.get("expanded") {
                        None => false,
                        Some(UiValue::Bool(open)) => *open,
                        _ => return None,
                    },
                    accepts_children: match fields.get("accepts-children") {
                        None => previous
                            .and_then(|model| model.row(key))
                            .is_some_and(|row| row.accepts_children),
                        Some(UiValue::Bool(accepts)) => *accepts,
                        _ => return None,
                    },
                })
            })
            .collect::<Option<Vec<_>>>()
            .ok_or(TreeModelError::InvalidRows)?;
        let mut model = Self::new(rows)?;
        if let Some(previous) = previous {
            model.inherit_view_state(previous);
        }
        Ok(model)
    }

    pub fn row(&self, key: &str) -> Option<&TreeRow> {
        Some(&self.entries.get(key)?.row)
    }

    /// The ordered children of a model row. `None` returns the roots.
    pub fn children(&self, parent: Option<&str>) -> Option<&[RowKey]> {
        Some(match parent {
            Some(parent) => &self.entries.get(parent)?.children,
            None => &self.roots,
        })
    }

    pub fn visible(&self) -> &[RowKey] {
        &self.visible
    }

    pub fn visible_index(&self, key: &str) -> Option<usize> {
        self.entries.get(key)?.visible
    }

    pub fn level(&self, key: &str) -> Option<usize> {
        Some(self.entries.get(key)?.level)
    }

    pub(super) fn position(&self, key: &str) -> Option<(usize, usize)> {
        let entry = self.entries.get(key)?;
        let siblings = self.children(entry.row.parent.as_deref())?;
        Some((entry.sibling, siblings.len()))
    }

    pub(super) fn expanded(&self) -> impl Iterator<Item = &RowKey> {
        self.expanded
            .iter()
            .filter(|&key| !self.entries[key].children.is_empty())
    }

    pub fn insert(&mut self, row: TreeRow, index: usize) -> Result<(), TreeModelError> {
        let (key, parent) = (row.key.clone(), row.parent.clone());
        if self.entries.contains_key(&key) {
            return Err(TreeModelError::DuplicateKey(key));
        }
        let siblings = self
            .children(parent.as_deref())
            .ok_or_else(|| TreeModelError::MissingKey(parent.clone().unwrap_or_default()))?;
        if index > siblings.len() {
            return Err(TreeModelError::InvalidIndex);
        }
        let at = self.child_span(parent.as_deref()).map(|range| {
            siblings
                .get(index)
                .and_then(|key| self.visible_index(key))
                .unwrap_or(range.end)
        });
        let mut entry = Entry::new(row);
        entry.level = parent
            .as_deref()
            .and_then(|parent| self.level(parent))
            .map_or(0, |level| level + 1);
        if entry.row.expanded {
            self.expanded.insert(key.clone());
        }
        self.entries.insert(key.clone(), entry);
        let siblings = if let Some(parent) = &parent {
            let entry = self.entry_mut(parent);
            entry.row.accepts_children = true;
            &mut entry.children
        } else {
            &mut self.roots
        };
        siblings.insert(index, key.clone());
        self.reindex_siblings(parent.as_ref(), index);
        if let Some(at) = at {
            self.splice_visible(at..at, vec![key]);
        }
        self.membership_revision = next_membership_revision();
        self.changed();
        Ok(())
    }

    pub fn remove_subtree(&mut self, key: &str) -> bool {
        let Some(entry) = self.entries.get(key) else {
            return false;
        };
        let (parent, sibling) = (entry.row.parent.clone(), entry.sibling);
        if let Some(index) = entry.visible {
            self.splice_visible(index..self.visible_end(key), Vec::new());
        }
        self.siblings_mut(parent.as_ref())
            .expect("linked model parent")
            .remove(sibling);
        self.reindex_siblings(parent.as_ref(), sibling);
        let mut pending = vec![RowKey::new(key)];
        while let Some(key) = pending.pop() {
            if let Some(entry) = self.entries.remove(&key) {
                self.expanded.remove(&key);
                pending.extend(entry.children);
            }
        }
        self.membership_revision = next_membership_revision();
        self.changed();
        true
    }

    /// Removes the requested subtrees and returns all removed keys in model preorder.
    /// Missing and duplicate keys are ignored, and a selected ancestor covers its descendants.
    /// Work is linear in the model and input sizes, with at most one visible index pass.
    pub fn remove_many(&mut self, keys: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<RowKey> {
        let selected: HashSet<_> = keys
            .into_iter()
            .filter_map(|key| {
                self.entries
                    .get_key_value(key.as_ref())
                    .map(|(key, _)| key.clone())
            })
            .collect();
        if selected.is_empty() {
            return Vec::new();
        }

        let roots: Vec<_> = self
            .preorder(|key| !selected.contains(key))
            .filter(|&key| selected.contains(key))
            .cloned()
            .collect();
        let mut parents = HashSet::new();
        let mut visible_changed = false;
        let mut removed = Vec::with_capacity(selected.len());
        let mut pending = Vec::new();
        for key in roots {
            let entry = &self.entries[&key];
            parents.insert(entry.row.parent.clone());
            visible_changed |= entry.visible.is_some();
            pending.push(key);
            while let Some(key) = pending.pop() {
                let entry = self.entries.remove(&key).expect("linked model row");
                self.expanded.remove(&key);
                pending.extend(entry.children.into_iter().rev());
                removed.push(key);
            }
        }
        for parent in &parents {
            let siblings = self
                .siblings_mut(parent.as_ref())
                .expect("linked model parent");
            let mut siblings = std::mem::take(siblings);
            let mut index = 0;
            siblings.retain(|key| {
                let Some(entry) = self.entries.get_mut(key) else {
                    return false;
                };
                entry.sibling = index;
                index += 1;
                true
            });
            *self
                .siblings_mut(parent.as_ref())
                .expect("linked model parent") = siblings;
        }
        if visible_changed {
            let mut index = 0;
            self.visible.retain(|key| {
                let Some(entry) = self.entries.get_mut(key) else {
                    return false;
                };
                entry.visible = Some(index);
                index += 1;
                true
            });
        }
        self.membership_revision = next_membership_revision();
        self.changed();
        removed
    }

    pub fn set_label(&mut self, key: &str, label: impl Into<SmolStr>) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        let label = label.into();
        if entry.row.label == label {
            return false;
        }
        entry.row.label = label;
        self.changed();
        true
    }

    pub fn set_expanded(&mut self, key: &str, open: bool) -> bool {
        let Some(entry) = self
            .entries
            .get(key)
            .filter(|entry| entry.row.expanded != open)
        else {
            return false;
        };
        let range = entry.visible.map(|index| index + 1..self.visible_end(key));
        self.entry_mut(key).row.expanded = open;
        if open {
            self.expanded.insert(RowKey::new(key));
        } else {
            self.expanded.remove(key);
        }
        if let Some(range) = range {
            self.refresh_visible(Some(key), range);
        }
        self.changed();
        true
    }

    /// Opens the requested branches and returns newly expanded keys in input order.
    pub fn expand_many(&mut self, keys: impl IntoIterator<Item = RowKey>) -> Vec<RowKey> {
        let mut opened = Vec::new();
        for key in keys {
            let Some(entry) = self.entries.get_mut(&key) else {
                continue;
            };
            if !entry.row.expanded && !entry.children.is_empty() {
                entry.row.expanded = true;
                self.expanded.insert(key.clone());
                opened.push(key);
            }
        }
        if !opened.is_empty() {
            self.refresh_visible(None, 0..self.visible.len());
            self.changed();
        }
        opened
    }

    pub(super) fn set_expanded_keys(&mut self, keys: &HashSet<&str>) {
        let expanded: HashSet<_> = keys
            .iter()
            .filter_map(|key| self.row(key).map(|row| row.key.clone()))
            .collect();
        if self.expanded == expanded {
            return;
        }
        for key in self.expanded.symmetric_difference(&expanded) {
            self.entries
                .get_mut(key)
                .expect("expanded model row")
                .row
                .expanded = expanded.contains(key);
        }
        self.expanded = expanded;
        self.refresh_visible(None, 0..self.visible.len());
        self.changed();
    }

    fn inherit_view_state(&mut self, previous: &Self) {
        let mut changed = false;
        let mut same_membership = self.entries.len() == previous.entries.len();
        for (key, entry) in &mut self.entries {
            let Some(old) = previous.entries.get(key) else {
                same_membership = false;
                continue;
            };
            if old.requested_expanded == entry.requested_expanded
                && old.row.expanded != entry.row.expanded
            {
                entry.row.expanded = old.row.expanded;
                if old.row.expanded {
                    self.expanded.insert(key.clone());
                } else {
                    self.expanded.remove(key);
                }
                changed = true;
            }
        }
        if same_membership {
            self.membership_revision = previous.membership_revision;
        }
        if changed {
            self.refresh_visible(None, 0..self.visible.len());
        }
    }

    /// Visits a key and its model ancestors regardless of whether their rows are resident.
    pub(super) fn ancestors<'a>(&'a self, key: &str) -> impl Iterator<Item = &'a RowKey> + 'a {
        std::iter::successors(self.row(key), |row| self.row(row.parent.as_deref()?))
            .map(|row| &row.key)
    }

    /// Checks whether a keyed drop would change the model without introducing a cycle.
    pub fn can_reparent(&self, drop: &TreeDrop) -> bool {
        self.plan_reparent(drop).is_ok()
    }

    /// Moves the selected subtrees in model order and returns one undoable command.
    /// Selected descendants move with their selected ancestor. Invalid drops leave the model intact.
    pub fn reparent_with_undo(&mut self, drop: &TreeDrop) -> Result<TreeReparent, TreeModelError> {
        let undo = self.plan_reparent(drop)?;
        self.relocate(&undo.original, &undo.destination());
        Ok(undo)
    }

    fn plan_reparent(&self, drop: &TreeDrop) -> Result<TreeReparent, TreeModelError> {
        let target = self.require(&drop.target)?;
        let selected: HashSet<_> = drop.sources.iter().collect();
        if selected.is_empty() {
            return Err(TreeModelError::EmptyMove);
        }
        for key in &selected {
            self.require(key)?;
        }
        if self
            .ancestors(&drop.target)
            .any(|key| selected.contains(key))
        {
            return Err(TreeModelError::Cycle);
        }
        let (parent, index) = match drop.zone {
            DropZone::Inside if target.row.accepts_children => {
                (Some(drop.target.clone()), target.children.len())
            }
            DropZone::Inside => return Err(TreeModelError::NotContainer(drop.target.clone())),
            DropZone::Before => (target.row.parent.clone(), target.sibling),
            DropZone::After => (target.row.parent.clone(), target.sibling + 1),
        };
        let original: Vec<_> = if selected.len() == 1 {
            vec![self.placement(&drop.sources[0])]
        } else {
            self.preorder(|key| !selected.contains(key))
                .filter(|&key| selected.contains(key))
                .map(|key| self.placement(key))
                .collect()
        };
        let index = index
            - original
                .iter()
                .filter(|p| p.parent == parent && p.index < index)
                .count();
        let undo = TreeReparent {
            original,
            parent,
            index,
        };
        if undo
            .original
            .iter()
            .enumerate()
            .all(|(offset, p)| p.parent == undo.parent && p.index == undo.index + offset)
        {
            return Err(TreeModelError::UnchangedMove);
        }
        Ok(undo)
    }

    /// Restores the exact original sibling indices after a reparent. A conflicting
    /// structural edit is rejected before any row changes parent.
    pub fn undo_reparent(&mut self, undo: &TreeReparent) -> Result<(), TreeModelError> {
        self.replay_reparent(&undo.destination(), &undo.original)
    }

    /// Restores the recorded destination, checking that the original positions still match.
    pub fn redo_reparent(&mut self, undo: &TreeReparent) -> Result<(), TreeModelError> {
        self.replay_reparent(&undo.original, &undo.destination())
    }

    fn replay_reparent(
        &mut self,
        from: &[Placement],
        to: &[Placement],
    ) -> Result<(), TreeModelError> {
        let moving: HashSet<_> = from.iter().map(|p| &p.key).collect();
        if from.iter().any(|p| {
            self.entries
                .get(&p.key)
                .is_none_or(|entry| entry.sibling != p.index || entry.row.parent != p.parent)
        }) {
            return Err(TreeModelError::UndoConflict);
        }
        let removals = grouped(from);
        for (parent, placements) in grouped(to) {
            let siblings = self
                .children(parent.map(RowKey::as_str))
                .ok_or(TreeModelError::UndoConflict)?;
            let removed = removals.get(&parent).map_or(0, Vec::len);
            if parent.is_some_and(|key| {
                !self.entries[key].row.accepts_children
                    || self.ancestors(key).any(|key| moving.contains(key))
            }) || placements
                .iter()
                .enumerate()
                .any(|(inserted, p)| p.index > siblings.len() - removed + inserted)
            {
                return Err(TreeModelError::UndoConflict);
            }
        }
        self.relocate(from, to);
        Ok(())
    }

    fn relocate(&mut self, from: &[Placement], to: &[Placement]) {
        // Refresh only the visible span of the smallest common ancestor of the edits.
        let mut scope = from[0].parent.clone();
        for parent in from.iter().chain(to).map(|p| p.parent.as_ref()) {
            if scope.is_none() {
                break;
            }
            scope = self.common_parent(scope.as_ref(), parent);
        }
        let range = self.child_span(scope.as_deref());
        let moving: HashSet<_> = from.iter().map(|p| &p.key).collect();
        for (parent, placements) in grouped(from) {
            let siblings = self.siblings_mut(parent).expect("linked model parent");
            let start = placements[0].index;
            let mut next = start;
            for previous in start..siblings.len() {
                if !moving.contains(&siblings[previous]) {
                    siblings.swap(next, previous);
                    next += 1;
                }
            }
            siblings.truncate(next);
            self.reindex_siblings(parent, start);
        }
        for (parent, placements) in grouped(to) {
            let level = parent
                .and_then(|key| self.level(key))
                .map_or(0, |level| level + 1);
            let siblings = self.siblings_mut(parent).expect("validated model parent");
            let start = placements[0].index;
            let mut remaining = siblings.split_off(start).into_iter();
            siblings.reserve(remaining.len() + placements.len());
            for p in &placements {
                siblings.extend(remaining.by_ref().take(p.index - siblings.len()));
                siblings.push(p.key.clone());
            }
            siblings.extend(remaining);
            for p in placements {
                self.entry_mut(&p.key).row.parent.clone_from(&p.parent);
                self.relevel(&p.key, level);
            }
            self.reindex_siblings(parent, start);
        }
        if let Some(range) = range {
            self.refresh_visible(scope.as_deref(), range);
        }
        self.changed();
    }

    fn common_parent(&self, left: Option<&RowKey>, right: Option<&RowKey>) -> Option<RowKey> {
        let (mut left, mut right) = (left?, right?);
        while left != right {
            let (a, b) = (&self.entries[left], &self.entries[right]);
            if a.level >= b.level {
                left = a.row.parent.as_ref()?;
            }
            if b.level >= a.level {
                right = b.row.parent.as_ref()?;
            }
        }
        Some(left.clone())
    }

    fn relevel(&mut self, key: &RowKey, level: usize) {
        if self.entries[key].level == level {
            return;
        }
        let mut pending = vec![(key.clone(), level)];
        while let Some((key, level)) = pending.pop() {
            let entry = self.entry_mut(&key);
            entry.level = level;
            pending.extend(entry.children.iter().cloned().map(|key| (key, level + 1)));
        }
    }

    /// Visits the full model in display order, optionally skipping a visited row's descendants.
    pub(super) fn preorder<'a>(
        &'a self,
        descend: impl Fn(&RowKey) -> bool + 'a,
    ) -> impl Iterator<Item = &'a RowKey> + 'a {
        let mut pending: Vec<_> = self.roots.iter().rev().collect();
        std::iter::from_fn(move || {
            let key = pending.pop()?;
            if descend(key) {
                pending.extend(self.entries[key].children.iter().rev());
            }
            Some(key)
        })
    }

    fn placement(&self, key: &RowKey) -> Placement {
        let entry = &self.entries[key];
        Placement {
            key: key.clone(),
            parent: entry.row.parent.clone(),
            index: entry.sibling,
        }
    }

    fn require(&self, key: &RowKey) -> Result<&Entry, TreeModelError> {
        self.entries
            .get(key)
            .ok_or_else(|| TreeModelError::MissingKey(key.clone()))
    }

    fn entry_mut(&mut self, key: &str) -> &mut Entry {
        self.entries.get_mut(key).expect("linked model row")
    }

    fn siblings_mut(&mut self, parent: Option<&RowKey>) -> Option<&mut Vec<RowKey>> {
        Some(match parent {
            Some(parent) => &mut self.entries.get_mut(parent)?.children,
            None => &mut self.roots,
        })
    }

    fn reindex_siblings(&mut self, parent: Option<&RowKey>, start: usize) {
        let siblings = match parent {
            Some(parent) => std::mem::take(&mut self.entry_mut(parent).children),
            None => std::mem::take(&mut self.roots),
        };
        for (index, key) in siblings.iter().enumerate().skip(start) {
            self.entry_mut(key).sibling = index;
        }
        *self.siblings_mut(parent).expect("linked model parent") = siblings;
    }

    fn visible_end(&self, key: &str) -> usize {
        self.ancestors(key)
            .find_map(|key| {
                let entry = &self.entries[key];
                let siblings = self.children(entry.row.parent.as_deref())?;
                self.visible_index(siblings.get(entry.sibling + 1)?)
            })
            .unwrap_or(self.visible.len())
    }

    fn child_span(&self, key: Option<&str>) -> Option<Range<usize>> {
        let Some(key) = key else {
            return Some(0..self.visible.len());
        };
        let entry = self.entries.get(key)?;
        let start = entry.visible? + 1;
        entry.row.expanded.then(|| start..self.visible_end(key))
    }

    fn refresh_visible(&mut self, parent: Option<&str>, range: Range<usize>) {
        let mut next = Vec::new();
        if parent.is_none_or(|key| self.entries[key].row.expanded) {
            let mut pending: Vec<_> = self.children(parent).unwrap_or(&[]).iter().rev().collect();
            while let Some(key) = pending.pop() {
                next.push(key.clone());
                let entry = &self.entries[key];
                if entry.row.expanded {
                    pending.extend(entry.children.iter().rev());
                }
            }
        }
        self.splice_visible(range, next);
    }

    fn splice_visible(&mut self, range: Range<usize>, rows: Vec<RowKey>) {
        let end = if range.len() == rows.len() {
            range.end
        } else {
            usize::MAX
        };
        for key in &self.visible[range.clone()] {
            self.entries
                .get_mut(key)
                .expect("visible model row")
                .visible = None;
        }
        let start = range.start;
        self.visible.splice(range, rows);
        let end = end.min(self.visible.len());
        for (index, key) in self.visible[start..end].iter().enumerate() {
            self.entries
                .get_mut(key)
                .expect("visible model row")
                .visible = Some(start + index);
        }
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

fn next_membership_revision() -> u64 {
    // A caller can replace a model in edit_tree_model, including with a new empty model.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl TreeReparent {
    /// Packages the move as one persistent entry for the document's edit history.
    pub fn into_history_entry(self, label: impl Into<SmolStr>) -> HistoryEntry<Self> {
        HistoryEntry::new(label, [self], true)
    }

    fn destination(&self) -> Vec<Placement> {
        self.original
            .iter()
            .enumerate()
            .map(|(offset, p)| Placement {
                key: p.key.clone(),
                parent: self.parent.clone(),
                index: self.index + offset,
            })
            .collect()
    }
}

fn grouped(placements: &[Placement]) -> HashMap<Option<&RowKey>, Vec<&Placement>> {
    let mut groups: HashMap<_, Vec<_>> = HashMap::new();
    for p in placements {
        groups.entry(p.parent.as_ref()).or_default().push(p);
    }
    for group in groups.values_mut() {
        group.sort_unstable_by_key(|p| p.index);
    }
    groups
}
