//! Pane maximize/zoom toggling and named workspace layout presets for `dockspace`.
//!
//! Presets are captured directly from `dockspace`'s typed read-only product view
//! (`DockspaceView` -> `DockspaceLayout`), avoiding JSON serialization overhead
//! and keeping `fret-dockspace` independent of `dockspace`'s optional `serde` feature.

use std::{collections::BTreeMap, fmt};

use dockspace::{
    host::LogicalHost,
    model::{
        DockspaceContainedLayout, DockspaceLayout, DockspaceLayoutError, DockspaceNode,
        DockspaceNodeView, DockspaceRootLayout, DockspaceRootView, DockspaceSurfaceLayout,
        DockspaceTabView, DockspaceView, ItemId, SurfaceId,
    },
    policy::DockPolicy,
    runtime::{DockspaceRuntimeError, DockspaceSession},
};

/// Errors produced when saving/applying workspace presets or toggling pane maximize.
#[derive(Debug)]
pub enum WorkspaceError {
    Runtime(DockspaceRuntimeError),
    Layout(DockspaceLayoutError),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runtime(err) => err.fmt(f),
            Self::Layout(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Runtime(err) => Some(err),
            Self::Layout(err) => Some(err),
        }
    }
}

impl From<DockspaceRuntimeError> for WorkspaceError {
    fn from(value: DockspaceRuntimeError) -> Self {
        Self::Runtime(value)
    }
}

impl From<DockspaceLayoutError> for WorkspaceError {
    fn from(value: DockspaceLayoutError) -> Self {
        Self::Layout(value)
    }
}

#[derive(Debug, Clone)]
struct MaximizedState {
    surface: SurfaceId,
    item: ItemId,
    hidden_siblings: Vec<ItemId>,
}

/// Captures a complete, validated [`DockspaceLayout`] snapshot from a live [`DockspaceView`],
/// preserving surfaces, main & contained floating roots, N-ary splits and weights, grids and
/// shares, tab selections, layout titles, central anchors, and hidden items.
pub fn capture_layout(view: DockspaceView<'_>) -> Result<DockspaceLayout, WorkspaceError> {
    let mut surfaces = Vec::new();
    for surface in view.surfaces() {
        let mut surface_layout = if let Some(main_root) = surface.main_root() {
            DockspaceSurfaceLayout::new(surface.id(), capture_root(main_root)?)
        } else {
            DockspaceSurfaceLayout::rootless(surface.id())
        };
        for floating in surface.contained() {
            if let Some(root) = floating.root() {
                surface_layout = surface_layout.with_contained(DockspaceContainedLayout::new(
                    floating.id(),
                    capture_root(root)?,
                    floating.rect(),
                ));
            }
        }
        surfaces.push(surface_layout);
    }
    let layout = if surfaces.is_empty() {
        DockspaceLayout::empty()
    } else {
        DockspaceLayout::new(surfaces)?
    };
    let hidden: Vec<ItemId> = view.hidden_items().collect();
    if hidden.is_empty() {
        Ok(layout)
    } else {
        Ok(layout.with_hidden_items(hidden)?)
    }
}

fn capture_root(root: DockspaceRootView<'_>) -> Result<DockspaceRootLayout, WorkspaceError> {
    let content = root
        .content()
        .ok_or(DockspaceLayoutError::InvalidTopology)?;
    let node = capture_node(content)?;
    Ok(DockspaceRootLayout::new(root.id(), node).allocation(root.allocation()))
}

fn capture_node(node: DockspaceNodeView<'_>) -> Result<DockspaceNode, WorkspaceError> {
    let built = if let Some(item) = node.item() {
        DockspaceNode::pane(item)
    } else if let Some(tabs) = node.tabs() {
        let tab_keys = tabs.tabs();
        let selected_index = tabs
            .selected()
            .and_then(|sel| tab_keys.iter().position(|&key| key == sel));
        let all_items = tabs
            .children()
            .all(|child| matches!(child, DockspaceTabView::Item(_)));
        if all_items {
            let items: Vec<ItemId> = tabs
                .children()
                .filter_map(|child| match child {
                    DockspaceTabView::Item(id) => Some(id),
                    DockspaceTabView::Layout(_) => None,
                })
                .collect();
            let selected_item = selected_index.and_then(|idx| items.get(idx).copied());
            if tabs.is_central() {
                DockspaceNode::central_tabs_with_selection(items, selected_item)?
            } else {
                DockspaceNode::tabs_with_selection(items, selected_item)?
            }
        } else {
            let mut children = Vec::with_capacity(tab_keys.len());
            for child in tabs.children() {
                match child {
                    DockspaceTabView::Item(id) => children.push(DockspaceNode::pane(id)),
                    DockspaceTabView::Layout(sub) => children.push(capture_node(sub)?),
                }
            }
            if tabs.is_central() {
                DockspaceNode::central_composed_tabs_with_selection(children, selected_index)?
            } else {
                DockspaceNode::composed_tabs_with_selection(children, selected_index)?
            }
        }
    } else if let Some(split) = node.split() {
        let mut children = Vec::with_capacity(split.child_count());
        for (child, weight) in split.children().zip(split.weights()) {
            children.push((capture_node(child)?, weight));
        }
        DockspaceNode::split(split.axis(), children)?
    } else if let Some(grid) = node.grid() {
        let mut children = Vec::with_capacity(grid.child_count());
        for child in grid.children() {
            children.push(capture_node(child)?);
        }
        if let Some(shares) = grid.shares().cloned() {
            DockspaceNode::grid_with_shares(grid.shape(), children, shares)?
        } else {
            DockspaceNode::grid(grid.shape(), children)?
        }
    } else {
        return Err(DockspaceLayoutError::InvalidTopology.into());
    };
    Ok(if let Some(title) = node.layout_title() {
        built.named(title)
    } else {
        built
    })
}

/// Hostless manager for pane maximize/zoom toggling and named workspace layout presets.
#[derive(Debug, Default, Clone)]
pub struct WorkspaceManager {
    maximized: Option<MaximizedState>,
    presets: BTreeMap<String, DockspaceLayout>,
}

impl WorkspaceManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the currently maximized `(surface, item)` pair, if any.
    pub fn maximized(&self) -> Option<(SurfaceId, ItemId)> {
        self.maximized.as_ref().map(|m| (m.surface, m.item))
    }

    /// Returns whether `item` is currently maximized.
    pub fn is_maximized(&self, item: ItemId) -> bool {
        self.maximized.as_ref().is_some_and(|m| m.item == item)
    }

    /// Toggles maximize/zoom for `item` on `surface`.
    ///
    /// Maximizing hides every other currently visible item on `surface` in one host frame
    /// while preserving layout membership, split weights, and tab order, then selects `item`.
    /// Toggling again (or calling [`Self::restore_maximized`]) reveals the exact items that
    /// were hidden during maximize.
    pub fn toggle_maximize(
        &mut self,
        dock: &mut DockspaceSession,
        surface: SurfaceId,
        item: ItemId,
    ) -> Result<Option<ItemId>, WorkspaceError> {
        if self
            .maximized
            .as_ref()
            .is_some_and(|state| state.surface == surface && state.item == item)
        {
            self.restore_maximized(dock)?;
            return Ok(None);
        }

        if !surface_contains_item(dock.view(), surface, item) {
            return Ok(None);
        }

        if self.maximized.is_some() {
            self.restore_maximized(dock)?;
        }

        let mut frame = dock.begin_host_frame()?;
        let view = frame.view();
        if !surface_contains_item(view, surface, item) {
            let _ = frame.commit()?;
            return Ok(None);
        }
        let mut hidden_siblings = Vec::new();
        if let Some(surface_view) = view.surface(surface) {
            let surface_items = surface_view
                .main_root()
                .into_iter()
                .chain(
                    surface_view
                        .contained()
                        .filter_map(|floating| floating.root()),
                )
                .flat_map(|root| root.items());
            for candidate in surface_items {
                if candidate != item && !view.item_is_hidden(candidate) {
                    hidden_siblings.push(candidate);
                }
            }
        }
        if view.item_is_hidden(item) {
            frame.set_item_visibility_current(item, true)?;
        }
        for &other in &hidden_siblings {
            frame.set_item_visibility_current(other, false)?;
        }
        frame.select_item_current(item)?;
        let _ = frame.commit()?;

        self.maximized = Some(MaximizedState {
            surface,
            item,
            hidden_siblings,
        });
        Ok(Some(item))
    }

    /// Restores the layout saved before [`Self::toggle_maximize`]. Returns `true` if restored.
    pub fn restore_maximized(
        &mut self,
        dock: &mut DockspaceSession,
    ) -> Result<bool, WorkspaceError> {
        let Some(state) = self.maximized.as_ref() else {
            return Ok(false);
        };
        let mut frame = dock.begin_host_frame()?;
        let view = frame.view();
        let existing: Vec<ItemId> = state
            .hidden_siblings
            .iter()
            .copied()
            .filter(|&id| view.item(id).is_some())
            .collect();
        let target = state.item;
        let target_exists = view.item(target).is_some();
        for other in existing {
            frame.set_item_visibility_current(other, true)?;
        }
        if target_exists {
            frame.select_item_current(target)?;
        }
        let _ = frame.commit()?;
        self.maximized = None;
        Ok(true)
    }

    /// Captures the live dockspace layout under `name` (e.g. `"Default"`, `"Animation"`, `"Lookdev"`).
    pub fn save_preset(
        &mut self,
        name: impl Into<String>,
        dock: &DockspaceSession,
    ) -> Result<(), WorkspaceError> {
        let layout = capture_layout(dock.view())?;
        self.presets.insert(name.into(), layout);
        Ok(())
    }

    /// Registers an authored [`DockspaceLayout`] under `name`.
    pub fn register_preset(&mut self, name: impl Into<String>, layout: DockspaceLayout) {
        self.presets.insert(name.into(), layout);
    }

    /// Lists registered workspace preset names in deterministic alphabetical order.
    pub fn preset_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.presets.keys().map(String::as_str)
    }

    /// Returns the stored [`DockspaceLayout`] for `name`, if registered.
    pub fn preset(&self, name: &str) -> Option<&DockspaceLayout> {
        self.presets.get(name)
    }

    /// Removes a named workspace preset and returns its layout if present.
    pub fn remove_preset(&mut self, name: &str) -> Option<DockspaceLayout> {
        self.presets.remove(name)
    }

    /// Builds a fresh [`DockspaceSession`] from a named preset under `policy`.
    /// Clears any active pane maximize state on success.
    pub fn build_preset_session(
        &mut self,
        name: &str,
        policy: DockPolicy,
    ) -> Result<Option<DockspaceSession>, WorkspaceError> {
        let Some(layout) = self.presets.get(name).cloned() else {
            return Ok(None);
        };
        let session = DockspaceSession::from_layout(layout, policy)?;
        self.maximized = None;
        Ok(Some(session))
    }

    /// Replaces `host`'s active layout with the named workspace preset under `policy`.
    /// Clears any active pane maximize state on success.
    pub fn apply_preset_to_host(
        &mut self,
        name: &str,
        host: &mut LogicalHost,
        policy: DockPolicy,
    ) -> Result<bool, WorkspaceError> {
        let Some(session) = self.build_preset_session(name, policy)? else {
            return Ok(false);
        };
        *host = LogicalHost::new(session)?;
        Ok(true)
    }
}

fn surface_contains_item(view: DockspaceView<'_>, surface: SurfaceId, item: ItemId) -> bool {
    view.surface(surface).is_some_and(|surface_view| {
        surface_view
            .main_root()
            .into_iter()
            .chain(
                surface_view
                    .contained()
                    .filter_map(|floating| floating.root()),
            )
            .flat_map(|root| root.items())
            .any(|candidate| candidate == item)
    })
}
