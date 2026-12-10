use std::{collections::HashSet, iter::successors, sync::Arc};

use fret_base::{ScrollAnchor, SizeModel, VirtualAxis};
use fret_core::{
    NodeId, NodeKind, NodeStyle, OccupantId, PathId, PointerFilter, UiAction, UiTree,
    layout::{Length, OverflowAnchor, Position},
    semantics::SemanticsFlags,
};
use fret_data::{
    DataStore, UiValue, VirtualRowPoolError,
    patch::{CompiledModule, EnvironmentScope, MountOptions, MountedBlueprint},
    store::StoreId,
};
use smol_str::SmolStr;

use crate::{
    DevToolsError, DevToolsSkin,
    skin::{count, validate_row},
};

const ROW_FIELDS: [&str; 5] = ["label", "depth", "branch", "expanded", "selected"];

/// A logical hierarchy item. `node` is independent of the recycled row's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementRow {
    pub node: NodeId,
    pub occupant: OccupantId,
    pub depth: usize,
    pub label: SmolStr,
    pub branch: bool,
    pub expanded: bool,
    pub selected: bool,
}

impl ElementRow {
    fn values(&self) -> [UiValue; ROW_FIELDS.len()] {
        [
            self.label.clone().into(),
            count(self.depth),
            self.branch.into(),
            self.expanded.into(),
            self.selected.into(),
        ]
    }
}

struct Entry {
    row: ElementRow,
    parent: Option<usize>,
}

#[derive(Default)]
pub(crate) struct Elements {
    rows: Vec<ElementRow>,
    query: SmolStr,
    revision: Option<u64>,
}

impl Elements {
    pub fn rows(&self) -> &[ElementRow] {
        &self.rows
    }

    pub fn toggle(&mut self, occupant: OccupantId, collapsed: &mut HashSet<OccupantId>) {
        if self
            .rows
            .iter()
            .any(|row| row.occupant == occupant && row.branch)
        {
            if !collapsed.remove(&occupant) {
                collapsed.insert(occupant);
            }
            self.revision = None;
        }
    }

    pub fn select(&mut self, previous: Option<OccupantId>, selected: Option<OccupantId>) {
        for row in self
            .rows
            .iter_mut()
            .filter(|row| Some(row.occupant) == previous || Some(row.occupant) == selected)
        {
            row.selected = Some(row.occupant) == selected;
        }
    }

    pub fn sync(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        selected: Option<OccupantId>,
        revision: u64,
        query: &str,
        collapsed: &HashSet<OccupantId>,
    ) -> bool {
        if self.revision == Some(revision) && self.query == query {
            return false;
        }
        let query_changed = self.query != query;
        self.revision = Some(revision);
        self.query = query.into();
        let query = query.trim().to_lowercase();
        let searching = !query.is_empty();
        let mut entries: Vec<Entry> = Vec::new();
        let mut pending = vec![(surface, None, 0)];
        let layers: Vec<_> = tree
            .layers()
            .paint_order_in(surface)
            .map(|layer| layer.root)
            .filter(|&node| !is_debug_root(tree, node))
            .collect();
        while let Some((node, parent, depth)) = pending.pop() {
            if is_debug_root(tree, node) {
                continue;
            }
            let Some((kind, occupant)) = tree.kind(node).zip(tree.occupant_id(node)) else {
                continue;
            };
            let expanded = searching || !collapsed.contains(&occupant);
            let index = entries.len();
            let layers = if node == surface {
                layers.as_slice()
            } else {
                &[]
            };
            let mut children = tree
                .children(node)
                .iter()
                .copied()
                .filter(|&child| tree.layer_surface(child).is_none() && !is_debug_root(tree, child))
                .chain(layers.iter().copied())
                .peekable();
            let branch = children.peek().is_some();
            if expanded {
                let start = pending.len();
                pending.extend(children.map(|child| (child, Some(index), depth + 1)));
                pending[start..].reverse();
            }
            entries.push(Entry {
                row: ElementRow {
                    node,
                    occupant,
                    depth,
                    label: label(tree, node, kind),
                    branch,
                    expanded: branch && expanded,
                    selected: selected == Some(occupant),
                },
                parent,
            });
        }
        if searching {
            let mut included = vec![false; entries.len()];
            for (index, entry) in entries.iter().enumerate().rev() {
                included[index] |= entry.row.label.to_lowercase().contains(&query)
                    || node_label(entry.row.node).to_lowercase().contains(&query);
                if included[index]
                    && let Some(parent) = entry.parent
                {
                    included[parent] = true;
                }
            }
            self.rows = entries
                .into_iter()
                .zip(included)
                .filter_map(|(entry, include)| include.then_some(entry.row))
                .collect();
        } else {
            self.rows = entries.into_iter().map(|entry| entry.row).collect();
        }
        query_changed
    }
}

pub(crate) fn is_debug_root(tree: &UiTree, node: NodeId) -> bool {
    tree.authored_semantics(node)
        .is_some_and(|sem| sem.flags.contains(SemanticsFlags::DEBUG_OVERLAY))
}

pub(crate) fn is_subject(tree: &UiTree, surface: NodeId, node: NodeId) -> bool {
    tree.kind(node).is_some()
        && successors(Some(node), |&node| {
            tree.layer_surface(node).or_else(|| tree.parent(node))
        })
        .take_while(|&id| !is_debug_root(tree, id))
        .any(|id| id == surface)
}

pub(crate) fn node_label(node: NodeId) -> String {
    format!("{node:?}")
}

fn label(tree: &UiTree, node: NodeId, kind: &NodeKind) -> SmolStr {
    let kind = match kind {
        NodeKind::Box => "box",
        NodeKind::Text(_) => "text",
        NodeKind::RichText(_) => "rich-text",
        NodeKind::Icon(_) => "icon",
        NodeKind::Sprite { .. } => "sprite",
        NodeKind::Viewport { .. } => "viewport",
        NodeKind::RenderSlot { .. } => "render-slot",
        NodeKind::Custom { .. } => "custom-material",
    };
    let key = tree
        .key(node)
        .filter(|_| !tree.semantic_flags(node).contains(SemanticsFlags::SECRET));
    key.map_or_else(
        || kind.into(),
        |key| smol_str::format_smolstr!("{kind} #{key}"),
    )
}

/// An element action captured while both the rendered row and subject were live.
#[derive(Debug)]
pub struct GuardedElementAction {
    action: UiAction,
    row: OccupantId,
    subject: OccupantId,
}

struct ResidentRow {
    mount: MountedBlueprint,
    fields: [PathId; ROW_FIELDS.len()],
    subject: Option<OccupantId>,
}

pub(crate) struct ElementRows {
    module: Arc<CompiledModule>,
    component: SmolStr,
    slots: Vec<ResidentRow>,
    store: StoreId,
    canvas: NodeId,
    viewport: NodeId,
    row_height: f32,
    capacity: usize,
}

impl ElementRows {
    pub fn mount(
        tree: &mut UiTree,
        store: &mut DataStore,
        viewport: NodeId,
        host: NodeId,
        skin: &DevToolsSkin,
    ) -> Result<Self, DevToolsError> {
        if skin.row_capacity == 0 || !skin.row_height.is_finite() || skin.row_height <= 0.0 {
            return Err(DevToolsError::RowGeometry);
        }
        let canvas = tree.spawn_child(
            host,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Percent(100.0);
                style.flex_shrink = 0.0;
                style.overflow_anchor = OverflowAnchor::None;
                style.pointer_filter = PointerFilter::IgnoreSelf;
            }),
        )?;
        let mut rows = Self {
            module: skin.module.clone(),
            component: skin.element_row.clone(),
            slots: Vec::new(),
            store: store.id(),
            canvas,
            viewport,
            row_height: skin.row_height,
            capacity: skin.row_capacity,
        };
        if let Err(error) = rows.add_slot(tree, store) {
            let _ = tree.remove_subtree(canvas);
            return Err(error);
        }
        Ok(rows)
    }

    fn add_slot(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<(), DevToolsError> {
        let mut mount = self.module.mount(
            tree,
            store,
            &self.component,
            MountOptions {
                environment: EnvironmentScope::Shared(tree.interaction_root(self.canvas)),
                track_changes: true,
                ..Default::default()
            },
        )?;
        let root = mount.root();
        let result = (|| {
            validate_row(tree, &mount)?;
            let mut paths = [PathId(0); ROW_FIELDS.len()];
            for (path, name) in paths.iter_mut().zip(ROW_FIELDS) {
                *path = mount
                    .state_path(None, name)
                    .filter(|&path| store.inspect_path(path).is_some_and(|field| field.writable))
                    .ok_or(DevToolsError::InvalidPort(name))?;
            }
            tree.append_child(self.canvas, root)?;
            tree.set_control_hidden(root, true);
            Ok(paths)
        })();
        match result {
            Ok(fields) => {
                self.slots.push(ResidentRow {
                    mount,
                    fields,
                    subject: None,
                });
                Ok(())
            }
            Err(error) => {
                mount.unmount(tree, store);
                Err(error)
            }
        }
    }

    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        rows: &[ElementRow],
        reset_scroll: bool,
    ) -> Result<(), DevToolsError> {
        let axis = VirtualAxis::new(
            rows.len(),
            1,
            SizeModel::Uniform(f64::from(self.row_height)),
        )
        .ok_or(DevToolsError::RowGeometry)?;
        let extent = tree
            .scroll_viewport_rect(self.viewport)
            .map(|rect| rect.height)
            .filter(|&height| height > 0.0)
            .or_else(|| match tree.style(self.viewport)?.height {
                Length::Px(height) if height > 0.0 => Some(height),
                _ => None,
            })
            .unwrap_or(self.row_height);
        let [x, offset] = tree.scroll_offset(self.viewport);
        let frame = axis.begin_frame(
            if reset_scroll { 0.0 } else { f64::from(offset) },
            f64::from(extent),
            ScrollAnchor::Start,
        );
        let plan = axis.plan(&frame, 0, &[], &[]);
        if plan.visible.len() > self.capacity {
            return Err(VirtualRowPoolError::Capacity(self.capacity).into());
        }
        while self.slots.len() < plan.visible.len() {
            self.add_slot(tree, store)?;
        }

        let projected = &rows[plan.visible.clone()];
        for slot in &mut self.slots {
            if slot
                .subject
                .is_some_and(|subject| !projected.iter().any(|row| row.occupant == subject))
            {
                slot.mount.hard_reset_state(tree, store)?;
                tree.retire_occupant(slot.mount.root());
                tree.set_control_hidden(slot.mount.root(), true);
                slot.subject = None;
            }
        }
        tree.node_mut(self.canvas)?
            .edit_style(|style| style.height = Length::Px(axis.total_size() as f32))?;
        for (index, row) in plan.visible.clone().zip(projected) {
            let slot_index = self
                .slots
                .iter()
                .position(|slot| slot.subject == Some(row.occupant))
                .or_else(|| self.slots.iter().position(|slot| slot.subject.is_none()))
                .ok_or(VirtualRowPoolError::Detached)?;
            let slot = &mut self.slots[slot_index];
            let mut changed = slot.subject != Some(row.occupant);
            for (path, value) in slot.fields.into_iter().zip(row.values()) {
                changed |= store.set(path, value);
            }
            let root = slot.mount.root();
            if changed {
                slot.mount.flush(tree, store)?;
                let _ = slot.mount.take_delta(store);
            }
            tree.node_mut(root)?.edit_style(|style| {
                style.position = Position::Absolute;
                style.inset.top = Length::Px(axis.prefix(index) as f32);
                style.inset.start = Length::Px(0.0);
                style.width = Length::Percent(100.0);
                style.height = Length::Px(self.row_height);
                style.overflow_anchor = OverflowAnchor::None;
                style.pointer_filter = PointerFilter::IgnoreSelf;
            })?;
            tree.set_control_hidden(root, false);
            slot.subject = Some(row.occupant);
        }
        if (plan.scroll_offset as f32) != offset {
            let _ = tree.set_scroll_offset(self.viewport, [x, plan.scroll_offset as f32]);
        }
        Ok(())
    }

    fn slot_for_source(&self, tree: &UiTree, source: NodeId) -> Option<&ResidentRow> {
        let slot = self
            .slots
            .iter()
            .find(|slot| slot.mount.is_live_node(source))?;
        (tree.parent(slot.mount.root()) == Some(self.canvas) && tree.is_available(source))
            .then_some(slot)
    }

    pub fn target(&self, tree: &UiTree, source: NodeId) -> Option<OccupantId> {
        self.slot_for_source(tree, source)?.subject
    }

    pub fn guard_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        action: UiAction,
    ) -> Option<GuardedElementAction> {
        if store.id() != self.store || action.surface().tree != tree.id() {
            return None;
        }
        let UiAction::Trigger { source, .. } = action else {
            return None;
        };
        let slot = self.slot_for_source(tree, source)?;
        Some(GuardedElementAction {
            row: tree.occupant_id(slot.mount.root())?,
            subject: slot.subject.filter(|subject| subject.is_live_in(tree))?,
            action,
        })
    }

    pub fn validate_action(
        &self,
        tree: &UiTree,
        guarded: GuardedElementAction,
    ) -> Option<UiAction> {
        let UiAction::Trigger { source, .. } = guarded.action else {
            return None;
        };
        let slot = self.slot_for_source(tree, source)?;
        (guarded.row.node == slot.mount.root()
            && guarded.row.is_live_in(tree)
            && guarded.subject.is_live_in(tree)
            && slot.subject == Some(guarded.subject))
        .then_some(guarded.action)
    }

    pub fn row_root(&self, node: NodeId) -> Option<NodeId> {
        Some(self.row_mount(node)?.root())
    }

    pub fn row_node(&self, node: NodeId, handle: &str) -> Option<NodeId> {
        self.row_mount(node)?.named_node(handle)
    }

    fn row_mount(&self, node: NodeId) -> Option<&MountedBlueprint> {
        self.slots
            .iter()
            .find(|slot| slot.subject.is_some_and(|subject| subject.node == node))
            .map(|slot| &slot.mount)
    }

    pub fn resident_slots(&self) -> usize {
        self.slots.len()
    }

    pub fn unmount(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        for mut slot in self.slots.drain(..) {
            slot.mount.unmount(tree, store);
        }
        let _ = tree.remove_subtree(self.canvas);
    }
}
