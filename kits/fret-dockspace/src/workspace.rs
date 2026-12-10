//! Native pane zoom/maximize toggling and named workspace layout presets for `dockspace` v0.3.0.

use std::{collections::BTreeMap, fmt};

use dockspace::{DockError, DockLayout, Dockspace, ItemId, SurfaceId, ZoomTarget};

/// Errors produced when saving/applying workspace presets or toggling pane zoom.
#[derive(Debug)]
pub struct WorkspaceError(pub DockError);

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl From<DockError> for WorkspaceError {
    fn from(value: DockError) -> Self {
        Self(value)
    }
}

/// Hostless manager for native `dockspace` zoom/maximize toggling and named workspace presets.
#[derive(Debug, Default, Clone)]
pub struct WorkspaceManager {
    presets: BTreeMap<String, DockLayout>,
}

impl WorkspaceManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether `item`'s container or root is currently zoomed on `surface`.
    pub fn is_maximized(dock: &Dockspace, surface: SurfaceId, item: ItemId) -> bool {
        let Some(zoomed) = dock.zoomed(surface) else {
            return false;
        };
        let Some(loc) = dock.item_location(item) else {
            return false;
        };
        loc.surface == surface
            && matches!(
                zoomed,
                ZoomTarget::Node(node) if node == loc.node
            )
            || (loc.surface == surface
                && matches!(zoomed, ZoomTarget::Root(root) if root == loc.root))
    }

    /// Toggles native non-destructive zoom for `item`'s container on `surface`.
    ///
    /// Returns `Ok(Some(ZoomTarget))` when zoomed, or `Ok(None)` when unzoomed or when
    /// `item` does not belong to `surface`.
    pub fn toggle_maximize(
        &mut self,
        dock: &mut Dockspace,
        surface: SurfaceId,
        item: ItemId,
    ) -> Result<Option<ZoomTarget>, WorkspaceError> {
        let Some(loc) = dock.item_location(item) else {
            return Ok(None);
        };
        if loc.surface != surface {
            return Ok(None);
        }
        let target = ZoomTarget::Node(loc.node);
        if Self::is_maximized(dock, surface, item) {
            dock.unzoom(surface)?;
            return Ok(None);
        }
        if !dock.policy().allow_zoom {
            return Err(DockError::PolicyRejected("zoom is disabled").into());
        }
        if !loc.visible {
            dock.set_item_visibility(item, true)?;
        }
        let _ = dock.activate_item(item)?;
        dock.zoom(surface, target)?;
        Ok(Some(target))
    }

    /// Exits temporary zoom on `surface` if active.
    pub fn restore_maximized(
        &mut self,
        dock: &mut Dockspace,
        surface: SurfaceId,
    ) -> Result<bool, WorkspaceError> {
        Ok(dock.unzoom(surface)?)
    }

    /// Captures and stores the live workspace layout under `name` using [`Dockspace::to_layout`].
    pub fn save_preset(&mut self, name: impl Into<String>, dock: &Dockspace) {
        self.presets.insert(name.into(), dock.to_layout());
    }

    /// Registers a pre-built [`DockLayout`] under `name`.
    pub fn insert_preset(&mut self, name: impl Into<String>, layout: DockLayout) {
        self.presets.insert(name.into(), layout);
    }

    /// Removes a stored preset by name.
    pub fn remove_preset(&mut self, name: &str) -> Option<DockLayout> {
        self.presets.remove(name)
    }

    /// Returns a stored preset layout by name.
    pub fn preset(&self, name: &str) -> Option<&DockLayout> {
        self.presets.get(name)
    }

    /// Lists all stored preset names in deterministic sorted order.
    pub fn preset_names(&self) -> impl Iterator<Item = &str> {
        self.presets.keys().map(String::as_str)
    }

    /// Applies the named preset atomically to `dock` via [`Dockspace::reset_layout`].
    ///
    /// Returns `Ok(false)` if no preset with `name` exists.
    pub fn apply_preset(
        &mut self,
        name: &str,
        dock: &mut Dockspace,
    ) -> Result<bool, WorkspaceError> {
        let Some(layout) = self.presets.get(name).cloned() else {
            return Ok(false);
        };
        dock.reset_layout(layout)?;
        Ok(true)
    }
}
