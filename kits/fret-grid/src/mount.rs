use std::collections::HashMap;

use fret_core::{
    NodeId, RemovalCursor, TreeId, UiAction, UiTree, UiValue, layout::Length,
    semantics::SemanticsRole,
};
use fret_data::{
    DataStore,
    patch::{CustomPropSpec, CustomTagSpec, MountDelta, MountedBlueprint},
    value::ValueKind,
};

use crate::{Grid, GridError, GridLayout, GridOptions, PoolChange, ScrollAnchor};

/// Compile with this spec for the `data_grid` skin tag and enable `MountOptions::track_changes`.
pub const DATA_GRID_TAG: CustomTagSpec = CustomTagSpec::new(
    "data_grid",
    &[
        prop("tile-width", ValueKind::Length),
        prop("tile-height", ValueKind::Length),
        prop("header-height", ValueKind::Length),
        prop("row-heights", ValueKind::List),
        prop("column-widths", ValueKind::List),
        prop("overscan", ValueKind::I64),
        prop("sticky-headers", ValueKind::Bool),
        prop("anchor-end", ValueKind::Bool),
    ],
);

const fn prop(name: &'static str, kind: ValueKind) -> CustomPropSpec {
    CustomPropSpec {
        name,
        kind,
        required: false,
    }
}

/// Owns the runtime grids for one tree.
#[derive(Debug, Default)]
pub struct GridMounts {
    entries: HashMap<NodeId, Entry>,
    removals: Option<(TreeId, RemovalCursor)>,
}

#[derive(Debug)]
struct Entry {
    grid: Grid,
    authored_layout: GridLayout,
    authored_options: GridOptions,
}

impl GridMounts {
    pub fn get(&self, node: NodeId) -> Option<&Grid> {
        self.entries.get(&node).map(|entry| &entry.grid)
    }

    pub fn get_mut(&mut self, node: NodeId) -> Option<&mut Grid> {
        self.entries.get_mut(&node).map(|entry| &mut entry.grid)
    }

    /// Applies a source `DragEnd` between grid roots. Pass the same root for a local reorder.
    pub fn apply_drop(
        &mut self,
        tree: &UiTree,
        origin: NodeId,
        destination: NodeId,
        action: &UiAction,
    ) -> Result<bool, GridError> {
        if origin == destination {
            return self
                .get_mut(destination)
                .map_or(Ok(false), |grid| grid.apply_drop(tree, action, None));
        }
        let [Some(origin), Some(destination)] =
            self.entries.get_disjoint_mut([&origin, &destination])
        else {
            return Ok(false);
        };
        destination
            .grid
            .apply_drop(tree, action, Some(&mut origin.grid))
    }

    /// Applies a shared delta after a mount, patch, or binding flush. Pass `None` for the
    /// final delta from `unmount`. Invalid runtime props leave the previous grid in effect.
    /// `on_remove` receives each retired slot before deletion if it is still in the tree.
    pub fn apply_delta(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mounted: Option<&MountedBlueprint>,
        delta: &MountDelta,
        mut on_remove: impl FnMut(&UiTree, NodeId),
    ) -> Vec<(NodeId, GridError)> {
        if self
            .removals
            .as_ref()
            .is_some_and(|(owner, _)| *owner != tree.id())
        {
            return Vec::new();
        }
        for &node in &delta.removed {
            self.remove(tree, node, &mut on_remove);
        }
        self.prune(tree, &mut on_remove);
        tree.reset_interactive_subtrees(
            delta
                .sessions_reset
                .iter()
                .filter_map(|&node| self.get(node))
                .flat_map(Grid::slot_nodes),
        );
        for &node in &delta.sessions_reset {
            if let Some(grid) = self.get_mut(node) {
                grid.reset_sessions();
            }
        }
        let mut errors = Vec::new();
        let Some(mounted) = mounted else {
            return errors;
        };
        for &node in delta.spawned.iter().chain(&delta.props_changed) {
            if tree.kind(node).is_none() {
                continue;
            }
            if mounted.tag(node) == Some(DATA_GRID_TAG.tag) {
                if let Err(error) = self.update(tree, store, mounted, node) {
                    errors.push((node, error));
                }
            } else {
                if let Some(grid) = self.get_mut(node)
                    && mounted
                        .active_prop(store, node, "role")
                        .is_some_and(|value| {
                            value.as_str().and_then(SemanticsRole::from_name)
                                == Some(SemanticsRole::ListBox)
                        })
                {
                    grid.preserve_collection_role(node);
                }
                self.remove(tree, node, &mut on_remove);
            }
        }
        errors
    }

    /// Discards grids whose roots were removed directly from the tree, even without a mount delta.
    pub fn prune(&mut self, tree: &mut UiTree, mut on_remove: impl FnMut(&UiTree, NodeId)) {
        let Some((owner, cursor)) = &mut self.removals else {
            return;
        };
        if *owner != tree.id() {
            return;
        }
        let removed: Vec<_> = match tree.drain_removals(cursor) {
            Ok(removed) => removed
                .filter(|root| self.entries.contains_key(root))
                .collect(),
            Err(_) => self
                .entries
                .keys()
                .copied()
                .filter(|&root| tree.kind(root).is_none())
                .collect(),
        };
        for root in removed {
            self.remove(tree, root, &mut on_remove);
        }
    }

    fn update(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mounted: &MountedBlueprint,
        node: NodeId,
    ) -> Result<(), GridError> {
        let (layout, options) = read_props(store, mounted, node)?;
        if let Some(entry) = self.entries.get_mut(&node) {
            let previous_options = entry.grid.options();
            let mut runtime_options = previous_options;
            if entry.authored_options.overscan != options.overscan {
                runtime_options.overscan = options.overscan;
            }
            if entry.authored_options.sticky_headers != options.sticky_headers {
                runtime_options.sticky_headers = options.sticky_headers;
            }
            if entry.authored_options.anchors[1] != options.anchors[1] {
                runtime_options.anchors[1] = options.anchors[1];
            }
            entry.grid.set_options(runtime_options);
            if let Err(error) = entry
                .grid
                .update_authored_layout(&entry.authored_layout, &layout)
            {
                entry.grid.set_options(previous_options);
                return Err(error);
            }
            entry.authored_layout = layout;
            entry.authored_options = options;
            entry.grid.invalidate_content();
            entry.grid.publish_collection_semantics(tree, node);
        } else {
            let mut grid = Grid::new(layout.clone())?;
            grid.set_options(options);
            grid.publish_collection_semantics(tree, node);
            self.removals
                .get_or_insert_with(|| (tree.id(), tree.removal_cursor()));
            self.entries.insert(
                node,
                Entry {
                    grid,
                    authored_layout: layout,
                    authored_options: options,
                },
            );
        }
        Ok(())
    }

    fn remove(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        on_remove: &mut impl FnMut(&UiTree, NodeId),
    ) {
        if let Some(mut entry) = self.entries.remove(&node) {
            detach(tree, &mut entry.grid, on_remove);
            if self.entries.is_empty() {
                self.removals = None;
            }
        }
    }
}

fn detach(tree: &mut UiTree, grid: &mut Grid, on_remove: &mut impl FnMut(&UiTree, NodeId)) {
    grid.detach_nodes(tree, |tree, change| {
        if let PoolChange::Remove { node, .. } = change {
            on_remove(tree, node);
        }
    });
}

fn read_props(
    store: &DataStore,
    mounted: &MountedBlueprint,
    node: NodeId,
) -> Result<(GridLayout, GridOptions), GridError> {
    let read = |name| mounted.active_prop(store, node, name);
    let tile_size = |name| {
        positive_size(&read(name).ok_or(GridError::InvalidProp(name))?)
            .ok_or(GridError::InvalidProp(name))
    };
    let bands = |name| read(name).filter(|value| *value != UiValue::Null);
    let layout = match (bands("row-heights"), bands("column-widths")) {
        (None, None) => {
            let tile_height = tile_size("tile-height")?;
            GridLayout::Responsive {
                tile_width: tile_size("tile-width")?,
                tile_height,
                header_height: read("header-height").map_or(Ok(tile_height), |value| {
                    positive_size(&value).ok_or(GridError::InvalidProp("header-height"))
                })?,
            }
        }
        (rows, columns) => GridLayout::Matrix {
            row_heights: size_list(rows, "row-heights")?,
            column_widths: size_list(columns, "column-widths")?,
        },
    };
    let bool_prop = |name, default| match read(name) {
        None => Ok(default),
        Some(UiValue::Bool(value)) => Ok(value),
        _ => Err(GridError::InvalidProp(name)),
    };
    let mut options = GridOptions::default();
    options.overscan = match read("overscan") {
        Some(UiValue::I64(value)) => {
            usize::try_from(value).map_err(|_| GridError::InvalidProp("overscan"))?
        }
        Some(UiValue::U64(value)) => {
            usize::try_from(value).map_err(|_| GridError::InvalidProp("overscan"))?
        }
        None => options.overscan,
        _ => return Err(GridError::InvalidProp("overscan")),
    };
    options.sticky_headers = bool_prop("sticky-headers", options.sticky_headers)?;
    if bool_prop("anchor-end", false)? {
        options.anchors[1] = ScrollAnchor::End;
    }
    Ok((layout, options))
}

fn size_list(value: Option<UiValue>, name: &'static str) -> Result<Vec<f64>, GridError> {
    let Some(UiValue::List(sizes)) = value else {
        return Err(GridError::InvalidProp(name));
    };
    sizes
        .iter()
        .map(|size| positive_size(size).ok_or(GridError::InvalidProp(name)))
        .collect()
}

fn positive_size(value: &UiValue) -> Option<f64> {
    let size = match value {
        UiValue::I64(size) => *size as f64,
        UiValue::U64(size) => *size as f64,
        UiValue::F64(size) => *size,
        UiValue::Length(Length::Px(size)) => f64::from(*size),
        _ => return None,
    };
    (size > 0.0 && size.is_finite()).then_some(size)
}
