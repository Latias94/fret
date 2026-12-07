use std::{
    collections::{BTreeMap, HashSet},
    iter::successors,
    ops::Range,
};

use fret_base::{ScrollAnchor, SizeModel, VirtualAxis};
use fret_core::{
    NodeId, NodeKind, NodeStyle, OccupantId, PointerFilter, UiAction, UiTree,
    layout::{Length, OverflowAnchor, Position},
    semantics::SemanticsFlags,
};
use fret_data::{DataStore, GuardedRowAction, UiValue, VirtualRowPool, VirtualRowPoolError};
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

pub(crate) struct ElementRows {
    pool: VirtualRowPool<OccupantId>,
    canvas: NodeId,
    viewport: NodeId,
    row_height: f32,
    capacity: usize,
    rendered: Range<usize>,
    window: Vec<OccupantId>,
    resident: BTreeMap<NodeId, OccupantId>,
}

impl ElementRows {
    pub fn mount(
        tree: &mut UiTree,
        store: &mut DataStore,
        viewport: NodeId,
        skin: &DevToolsSkin,
    ) -> Result<Self, DevToolsError> {
        if skin.row_capacity == 0 || !skin.row_height.is_finite() || skin.row_height <= 0.0 {
            return Err(DevToolsError::RowGeometry);
        }
        let canvas = tree.spawn_child(
            viewport,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Percent(100.0);
                style.flex_shrink = 0.0;
                style.overflow_anchor = OverflowAnchor::None;
                style.pointer_filter = PointerFilter::IgnoreSelf;
            }),
        )?;
        let mut pool = VirtualRowPool::new(
            skin.module.clone(),
            skin.element_row.clone(),
            skin.row_capacity,
            ROW_FIELDS,
        );
        let probe = tree
            .occupant_id(canvas)
            .ok_or(VirtualRowPoolError::Detached)?;
        let values = [
            "".into(),
            0.into(),
            false.into(),
            false.into(),
            false.into(),
        ];
        let result = (|| {
            pool.reconcile(tree, store, canvas, [(probe, values.as_slice())])?;
            validate_row(
                tree,
                pool.row_mount(&probe)
                    .ok_or(VirtualRowPoolError::Detached)?,
            )?;
            pool.reconcile(tree, store, canvas, [])?;
            Ok(())
        })();
        if let Err(error) = result {
            pool.unmount(tree, store)?;
            let _ = tree.remove_subtree(canvas);
            return Err(error);
        }
        Ok(Self {
            pool,
            canvas,
            viewport,
            row_height: skin.row_height,
            capacity: skin.row_capacity,
            rendered: 0..0,
            window: Vec::new(),
            resident: BTreeMap::new(),
        })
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

        let height = Length::Px(axis.total_size() as f32);
        tree.node_mut(self.canvas)?
            .edit_style(|style| style.height = height)?;
        let projected = &rows[plan.visible.clone()];
        let membership_changed = self.rendered != plan.visible
            || self
                .window
                .iter()
                .copied()
                .ne(projected.iter().map(|row| row.occupant));
        let values: Vec<_> = projected.iter().map(ElementRow::values).collect();
        if membership_changed {
            self.pool.reconcile(
                tree,
                store,
                self.canvas,
                projected
                    .iter()
                    .zip(&values)
                    .map(|(row, values)| (row.occupant, values.as_slice())),
            )?;
            self.resident.clear();
            self.window.clear();
            self.window.extend(projected.iter().map(|row| row.occupant));
        }

        for ((index, row), values) in plan.visible.clone().zip(projected).zip(values) {
            if membership_changed {
                let mount = self
                    .pool
                    .row_mount(&row.occupant)
                    .ok_or(VirtualRowPoolError::Detached)?;
                let root = mount.root();
                tree.node_mut(root)?.edit_style(|style| {
                    style.position = Position::Absolute;
                    style.inset.top = Length::Px(axis.prefix(index) as f32);
                    style.inset.start = Length::Px(0.0);
                    style.width = Length::Percent(100.0);
                    style.height = Length::Px(self.row_height);
                    style.overflow_anchor = OverflowAnchor::None;
                    style.pointer_filter = PointerFilter::IgnoreSelf;
                })?;
                self.resident.insert(root, row.occupant);
            }
            if let Some(token) = self.pool.slot_token(&row.occupant) {
                for (field, value) in ROW_FIELDS.into_iter().zip(values) {
                    if let Some(path) = self.pool.row_path(&row.occupant, field)
                        && store.public_value(path) != Some(&value)
                    {
                        let _ = self.pool.set_guarded(tree, store, token, path, value);
                    }
                }
            }
        }
        self.pool.flush(tree, store)?;
        self.rendered = plan.visible;
        if (plan.scroll_offset as f32) != offset {
            let _ = tree.set_scroll_offset(self.viewport, [x, plan.scroll_offset as f32]);
        }
        Ok(())
    }

    pub fn target(&self, tree: &UiTree, source: NodeId) -> Option<OccupantId> {
        successors(Some(source), |&node| tree.parent(node))
            .find_map(|node| self.resident.get(&node).copied())
    }

    pub fn guard_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        action: UiAction,
    ) -> Option<GuardedRowAction> {
        self.pool.guard_action(tree, store, action)
    }

    pub fn validate_action(&self, tree: &UiTree, action: GuardedRowAction) -> Option<UiAction> {
        self.pool.validate_action(tree, action)
    }

    pub fn row_root(&self, node: NodeId) -> Option<NodeId> {
        let occupant = self.window.iter().find(|occupant| occupant.node == node)?;
        Some(self.pool.row_mount(occupant)?.root())
    }

    pub fn resident_slots(&self) -> usize {
        self.pool.resident_slots()
    }

    pub fn unmount(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), DevToolsError> {
        self.pool.unmount(tree, store)?;
        let _ = tree.remove_subtree(self.canvas);
        Ok(())
    }
}
