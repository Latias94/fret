//! Opt-in deterministic frame observations and semantic snapshots.

use std::{
    fmt,
    hash::{Hash, Hasher},
    sync::Mutex,
};

use bitflags::bitflags;
use fret_render::{DrawList, Rect};
use rustc_hash::FxHasher;
use smol_str::SmolStr;

use crate::layout::Display;
use crate::{DirtyFlags, NodeId, NodeKind, PseudoState, UiTree};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidationCause {
    Mutation,
    Topology,
    Property,
    Interaction,
    Transform,
    Semantics,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoreFrameStats {
    pub live_nodes: usize,
    pub spawned: usize,
    pub removed: usize,
    pub invalidations: usize,
    pub layout_passes: usize,
    pub input_events: usize,
    pub draw_commands: usize,
    pub glyphs: usize,
    pub semantics_fingerprint: u64,
    pub draw_list_fingerprint: u64,
}

pub trait UiObserver: Send {
    fn on_frame(&mut self, stats: CoreFrameStats);
    fn on_invalidation(&mut self, _node: NodeId, _flags: DirtyFlags, _cause: InvalidationCause) {}
}

pub(crate) struct Observation {
    observer: Box<dyn UiObserver>,
    pending: CoreFrameStats,
}

impl fmt::Debug for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Observation")
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
    pub struct SnapshotFlags: u8 {
        const SECRET = 1;
        const DEBUG_OVERLAY = 2;
        const AGENT_HIDDEN = 4;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SnapshotRole {
    Box,
    Text,
    Button,
    Image,
    Viewport,
    Custom,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Semantics {
    pub role: Option<SnapshotRole>,
    pub label: Option<SmolStr>,
    pub flags: SnapshotFlags,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SnapshotMode {
    #[default]
    Public,
    Inspector,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotNode {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub key: Option<SmolStr>,
    pub role: SnapshotRole,
    pub label: Option<SmolStr>,
    pub bounds: Rect,
    pub state: PseudoState,
    pub flags: SnapshotFlags,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UiSnapshot {
    pub nodes: Vec<SnapshotNode>,
    pub focused: Option<NodeId>,
}

impl UiSnapshot {
    pub fn fingerprint(&self) -> u64 {
        let mut hash = FxHasher::default();
        self.focused.hash(&mut hash);
        for node in &self.nodes {
            (
                node.id,
                node.parent,
                &node.key,
                node.role,
                &node.label,
                node.state,
                node.flags,
            )
                .hash(&mut hash);
            let Rect {
                x,
                y,
                width,
                height,
            } = node.bounds;
            [x, y, width, height].map(f32::to_bits).hash(&mut hash);
        }
        hash.finish()
    }
}

impl UiTree {
    pub fn set_observer(&mut self, observer: Option<Box<dyn UiObserver>>) {
        self.observation = observer.map(|observer| {
            Mutex::new(Observation {
                observer,
                pending: CoreFrameStats::default(),
            })
        });
    }

    pub fn set_semantics(&mut self, id: NodeId, semantics: Option<Semantics>) {
        if self.kind(id).is_none() || self.semantics.get(id) == semantics.as_ref() {
            return;
        }
        if let Some(semantics) = semantics {
            self.semantics.insert(id, semantics);
        } else {
            self.semantics.remove(id);
        }
        self.invalidate(id, DirtyFlags::A11Y, InvalidationCause::Semantics);
    }

    pub fn snapshot(&self, mode: SnapshotMode) -> UiSnapshot {
        let mut snapshot = UiSnapshot::default();
        let mut stack = Vec::new();
        stack.extend(self.layers().paint_order().rev().map(|layer| {
            let ancestors = std::iter::successors(self.parent(layer.root), |&id| self.parent(id));
            let flags = ancestors
                .filter_map(|id| self.semantics.get(id))
                .fold(SnapshotFlags::empty(), |flags, semantics| {
                    flags | semantics.flags
                });
            (layer.root, None, flags)
        }));
        stack.extend(
            self.roots()
                .filter(|&id| !self.layers().is_layer_root(id))
                .map(|id| (id, None, SnapshotFlags::empty())),
        );
        let focused = self.focused();
        while let Some((id, parent, inherited)) = stack.pop() {
            if self.styles[id].display == Display::None {
                continue;
            }
            let semantics = self.semantics.get(id);
            let flags = semantics.map_or(inherited, |node| inherited | node.flags);
            if mode == SnapshotMode::Public
                && flags.intersects(SnapshotFlags::DEBUG_OVERLAY | SnapshotFlags::AGENT_HIDDEN)
            {
                continue;
            }
            let role =
                semantics
                    .and_then(|node| node.role)
                    .unwrap_or_else(|| match &self.kinds[id] {
                        NodeKind::Box if self.event_action(id, "click").is_some() => {
                            SnapshotRole::Button
                        }
                        NodeKind::Box => SnapshotRole::Box,
                        NodeKind::Text(_) => SnapshotRole::Text,
                        NodeKind::Sprite { .. } => SnapshotRole::Image,
                        NodeKind::Viewport { .. } => SnapshotRole::Viewport,
                        NodeKind::Custom { .. } => SnapshotRole::Custom,
                    });
            let (label, key) = if flags.contains(SnapshotFlags::SECRET) {
                (None, None)
            } else {
                let label = semantics.and_then(|node| node.label.clone()).or_else(|| {
                    match &self.kinds[id] {
                        NodeKind::Text(text) => Some(text.clone()),
                        _ => None,
                    }
                });
                (label, self.key(id).map(SmolStr::new))
            };
            if focused == Some(id) {
                snapshot.focused = focused;
            }
            snapshot.nodes.push(SnapshotNode {
                id,
                parent,
                key,
                role,
                label,
                bounds: self.visual_bounds(id).unwrap_or_default(),
                state: self.pseudo_state(id),
                flags,
            });
            stack.extend(
                self.children(id)
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&child| !self.layers().is_layer_root(child))
                    .map(|child| (child, Some(id), flags)),
            );
        }
        snapshot
    }

    pub(crate) fn track_observation(&mut self, update: impl FnOnce(&mut CoreFrameStats)) {
        if let Some(observation) = &mut self.observation {
            update(
                &mut observation
                    .get_mut()
                    .expect("observer lock poisoned")
                    .pending,
            );
        }
    }

    pub(crate) fn observe_invalidation(
        &mut self,
        id: NodeId,
        flags: DirtyFlags,
        cause: InvalidationCause,
    ) {
        if let Some(observation) = &mut self.observation {
            let observation = observation.get_mut().expect("observer lock poisoned");
            observation.pending.invalidations += 1;
            observation.observer.on_invalidation(id, flags, cause);
        }
    }

    /// Reports the current semantics and the draw list actually used for the frame.
    /// Extraction calls this automatically. Call it with a reused list for a cached frame.
    pub fn observe_frame(&self, list: &DrawList) {
        if let Some(observation) = &self.observation {
            let mut observation = observation.lock().expect("observer lock poisoned");
            let mut stats = std::mem::take(&mut observation.pending);
            stats.live_nodes = self.len();
            stats.draw_commands = list.commands.len();
            stats.glyphs = list.glyphs.len();
            stats.semantics_fingerprint = self.snapshot(SnapshotMode::Public).fingerprint();
            stats.draw_list_fingerprint = list.fingerprint();
            observation.observer.on_frame(stats);
        }
    }
}
