//! Pane maximize/zoom toggling and named workspace layout presets for `dockspace`.

use std::{collections::BTreeMap, fmt};

use dockspace::{
    model::{ItemId, SurfaceId},
    runtime::{
        DockspaceRuntimeError, DockspaceSession,
        persistence::{
            DockspaceDocumentId, DockspacePersistenceError, PreparedDockspaceDocumentRestore,
        },
    },
};

/// Errors produced when saving/applying workspace presets or toggling pane maximize.
#[derive(Debug)]
pub enum WorkspaceError {
    Runtime(DockspaceRuntimeError),
    Persistence(DockspacePersistenceError),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runtime(err) => err.fmt(f),
            Self::Persistence(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Runtime(err) => Some(err),
            Self::Persistence(err) => Some(err),
        }
    }
}

impl From<DockspaceRuntimeError> for WorkspaceError {
    fn from(value: DockspaceRuntimeError) -> Self {
        Self::Runtime(value)
    }
}

impl From<DockspacePersistenceError> for WorkspaceError {
    fn from(value: DockspacePersistenceError) -> Self {
        Self::Persistence(value)
    }
}

#[derive(Debug, Clone)]
struct MaximizedState {
    surface: SurfaceId,
    item: ItemId,
    hidden_siblings: Vec<ItemId>,
}

/// Hostless manager for pane maximize/zoom toggling and named workspace layout presets.
#[derive(Debug, Default, Clone)]
pub struct WorkspaceManager {
    maximized: Option<MaximizedState>,
    presets: BTreeMap<String, Vec<u8>>,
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

        if self.maximized.is_some() {
            self.restore_maximized(dock)?;
        }

        let mut frame = dock.begin_host_frame()?;
        let view = frame.view();
        if view.item(item).is_none() {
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
        let Some(state) = self.maximized.take() else {
            return Ok(false);
        };
        let mut frame = dock.begin_host_frame()?;
        let view = frame.view();
        let existing: Vec<ItemId> = state
            .hidden_siblings
            .into_iter()
            .filter(|&id| view.item(id).is_some())
            .collect();
        let target_exists = view.item(state.item).is_some();
        for other in existing {
            frame.set_item_visibility_current(other, true)?;
        }
        if target_exists {
            frame.select_item_current(state.item)?;
        }
        let _ = frame.commit()?;
        Ok(true)
    }

    /// Captures the live dockspace document JSON under `name` (e.g. `"Default"`, `"Animation"`, `"Lookdev"`).
    pub fn save_preset(
        &mut self,
        name: impl Into<String>,
        dock: &mut DockspaceSession,
    ) -> Result<(), WorkspaceError> {
        let json = dock.save_document_json()?;
        self.presets.insert(name.into(), json);
        Ok(())
    }

    /// Registers raw dockspace document JSON bytes under `name`.
    pub fn register_preset_json(&mut self, name: impl Into<String>, json: Vec<u8>) {
        self.presets.insert(name.into(), json);
    }

    /// Lists registered workspace preset names in deterministic alphabetical order.
    pub fn preset_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.presets.keys().map(String::as_str)
    }

    /// Returns the stored document JSON bytes for `name`, if registered.
    pub fn preset_json(&self, name: &str) -> Option<&[u8]> {
        self.presets.get(name).map(Vec::as_slice)
    }

    /// Removes a named workspace preset and returns its JSON bytes if present.
    pub fn remove_preset(&mut self, name: &str) -> Option<Vec<u8>> {
        self.presets.remove(name)
    }

    /// Prepares a named preset for rollbackable restoration against `dock`.
    pub fn prepare_preset(
        &self,
        name: &str,
        dock: &DockspaceSession,
        recognize_external_item: impl Fn(DockspaceDocumentId, &str) -> bool,
    ) -> Result<Option<PreparedDockspaceDocumentRestore>, WorkspaceError> {
        let Some(bytes) = self.presets.get(name) else {
            return Ok(None);
        };
        let prepared = dock.prepare_document_restore_json(bytes, recognize_external_item)?;
        Ok(Some(prepared))
    }

    /// Restores a named workspace preset onto `dock` in one rollbackable document-restore frame.
    /// Clears any active pane maximize state on success.
    pub fn apply_preset(
        &mut self,
        name: &str,
        dock: &mut DockspaceSession,
        recognize_external_item: impl Fn(DockspaceDocumentId, &str) -> bool,
    ) -> Result<bool, WorkspaceError> {
        let Some(prepared) = self.prepare_preset(name, dock, recognize_external_item)? else {
            return Ok(false);
        };
        let frame = dock.begin_document_restore_frame(&prepared)?;
        let _ = frame.commit()?;
        self.maximized = None;
        Ok(true)
    }
}
