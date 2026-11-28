//! Standalone host session, multi-window bindings, and lifecycle hooks (`P3-U4`).

use fret_core::{UiAction, UiTree};
use fret_data::DataStore;
use fret_render::DrawList;
use fret_wgpu::WgpuUiRenderer;
use thiserror::Error;

/// Logical host window identifier (multi-viewport safe).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostWindowId(pub u64);

/// Configuration for launching a standalone Fret host window.
#[derive(Debug, Clone)]
pub struct HostConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub enable_hot_reload: bool,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            title: String::from("Fret"),
            width: 1280,
            height: 720,
            enable_hot_reload: cfg!(debug_assertions),
        }
    }
}

/// Maps a native `winit` window id to its accessibility root id and Fret host state.
#[derive(Debug)]
pub struct HostWindowBinding {
    pub host_id: HostWindowId,
    pub native_id: winit::window::WindowId,
    pub a11y_root: accesskit::NodeId,
}

/// Standalone UI host state combining retained tree, data store, draw list, and `wgpu` renderer.
#[derive(Debug)]
pub struct HostSession {
    pub config: HostConfig,
    pub tree: UiTree,
    pub store: DataStore,
    pub draw_list: DrawList,
    pub renderer: Option<WgpuUiRenderer>,
}

impl HostSession {
    pub fn new(config: HostConfig) -> Self {
        Self {
            config,
            tree: UiTree::new(),
            store: DataStore::new(),
            draw_list: DrawList::with_capacity(256, 1024),
            renderer: None,
        }
    }
}

/// Host-level application lifecycle hook for standalone tools and editors.
pub trait HostApp {
    fn on_actions(&mut self, actions: &[UiAction]);
}

/// Errors returned by standalone host setup or execution.
#[derive(Debug, Error)]
pub enum HostError {
    #[error("winit event loop error: {0}")]
    EventLoop(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_session_initializes_reusable_buffers() {
        let session = HostSession::new(HostConfig::default());
        assert!(session.tree.is_empty());
        assert!(session.renderer.is_none());
        assert!(session.draw_list.commands.capacity() >= 256);
    }
}
