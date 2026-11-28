//! Opt-in deterministic frame observations and semantic snapshots.

use std::{
    fmt,
    hash::{Hash, Hasher},
    iter::successors,
    sync::Mutex,
};

use bitflags::bitflags;
use fret_render::{DrawList, Rect};
use rustc_hash::FxHasher;
use smol_str::SmolStr;

use crate::{
    DirtyFlags, NodeId, NodeKind, PseudoState, UiTree,
    layout::Display,
    tree::{accessors, records, set_sparse},
};

records! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum InvalidationCause { Mutation, Topology, Property, Interaction, Transform, Semantics, }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub struct CoreFrameStats {
        pub live_nodes: usize, pub spawned: usize, pub removed: usize, pub invalidations: usize,
        pub layout_passes: usize, pub affine_refreshes: usize, pub input_events: usize,
        pub draw_commands: usize, pub glyphs: usize,
        pub semantics_fingerprint: u64, pub draw_list_fingerprint: u64,
    }
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub enum SnapshotRole { Box, Text, Button, Image, Viewport, Custom, }
    #[derive(Clone, Default, PartialEq, Eq)]
    pub struct Semantics { pub role: Option<SnapshotRole>, pub label: Option<SmolStr>, pub flags: SnapshotFlags }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub enum SnapshotMode { #[default] Public, Inspector, }
    #[derive(Clone, PartialEq)]
    pub struct SnapshotNode {
        pub id: NodeId, pub parent: Option<NodeId>, pub key: Option<SmolStr>, pub role: SnapshotRole,
        pub label: Option<SmolStr>, pub bounds: Rect, pub state: PseudoState, pub flags: SnapshotFlags,
    }
    #[derive(Clone, Default, PartialEq)]
    pub struct UiSnapshot { pub nodes: Vec<SnapshotNode>, pub focused: Option<NodeId> }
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

impl UiSnapshot {
    pub fn fingerprint(&self) -> u64 {
        let mut hash = FxHasher::default();
        self.focused.hash(&mut hash);
        for node in &self.nodes {
            let bounds = node.bounds;
            let bits = [bounds.x, bounds.y, bounds.width, bounds.height].map(f32::to_bits);
            (node.id, node.parent, &node.key, node.role).hash(&mut hash);
            (&node.label, node.state, node.flags, bits).hash(&mut hash);
        }
        hash.finish()
    }
}

impl UiTree {
    accessors! {
        pub(crate) fn layer_roots(&self) -> impl DoubleEndedIterator<Item = NodeId> + '_ =
            self.layers().paint_order().map(|layer| layer.root);
        pub(crate) fn inline_children(&self, id: NodeId) -> impl DoubleEndedIterator<Item = NodeId> + '_ =
            self.children(id).iter().copied().filter(|&child| !self.layers().is_layer_root(child));
        fn observation_mut(&mut self) -> Option<&mut Observation> =
            self.observation.as_mut().map(|observer| observer.get_mut().expect("observer lock poisoned"));
        pub fn set_observer(&mut self, observer: Option<Box<dyn UiObserver>>) -> () = {
            let pending = CoreFrameStats::default();
            self.observation = observer.map(|observer| Mutex::new(Observation { observer, pending }));
        };
    }

    pub fn set_semantics(&mut self, id: NodeId, semantics: Option<Semantics>) {
        if self.kind(id).is_some() && set_sparse(&mut self.semantics, id, semantics) {
            self.invalidate(id, DirtyFlags::A11Y, InvalidationCause::Semantics);
        }
    }

    pub fn snapshot(&self, mode: SnapshotMode) -> UiSnapshot {
        use SnapshotRole as Role;
        let overlays = self.layer_roots().rev().map(|id| {
            // Layers are detached visually, but still inherit authored privacy flags.
            let parents = successors(self.parent(id), |&id| self.parent(id));
            let flags = parents.filter_map(|id| self.semantics.get(id).map(|s| s.flags));
            (id, None, flags.collect())
        });
        let inline = self
            .layout
            .root_ids()
            .filter(|&id| !self.layers().is_layer_root(id));
        let roots = inline.map(|id| (id, None, SnapshotFlags::empty()));
        let mut stack: Vec<_> = overlays.chain(roots).collect();
        let (focused, empty) = (self.focused(), Semantics::default());
        let mut snapshot = UiSnapshot::default();
        let hidden = SnapshotFlags::DEBUG_OVERLAY | SnapshotFlags::AGENT_HIDDEN;
        while let Some((id, parent, inherited)) = stack.pop() {
            let semantics = self.semantics.get(id).unwrap_or(&empty);
            let flags = inherited | semantics.flags;
            let private = mode == SnapshotMode::Public && flags.intersects(hidden);
            if private || self.styles[id].display == Display::None {
                continue;
            }
            let (role, text) = match &self.kinds[id] {
                NodeKind::Box if self.event_action(id, "click").is_some() => (Role::Button, None),
                NodeKind::Box => (Role::Box, None),
                NodeKind::Text(text) => (Role::Text, Some(text)),
                NodeKind::RichText(text) => (Role::Text, Some(&text.text)),
                NodeKind::Sprite { .. } => (Role::Image, None),
                NodeKind::Viewport { .. } => (Role::Viewport, None),
                NodeKind::Custom { .. } => (Role::Custom, None),
            };
            let readable = !flags.contains(SnapshotFlags::SECRET);
            let key = readable.then(|| self.key(id)).flatten();
            let label = semantics.label.as_ref().or(text).filter(|_| readable);
            snapshot.focused = snapshot.focused.or(focused.filter(|&focus| id == focus));
            snapshot.nodes.push(SnapshotNode {
                id,
                parent,
                key: key.map(SmolStr::new),
                role: semantics.role.unwrap_or(role),
                label: label.cloned(),
                bounds: self.visual_bounds(id).unwrap_or_default(),
                state: self.pseudo_state(id),
                flags,
            });
            let children = self.inline_children(id).rev();
            stack.extend(children.map(|child| (child, Some(id), flags)));
        }
        snapshot
    }

    pub(crate) fn track_observation(&mut self, update: impl FnOnce(&mut CoreFrameStats)) {
        if let Some(observation) = self.observation_mut() {
            update(&mut observation.pending);
        }
    }

    pub(crate) fn observe_invalidation(
        &mut self,
        id: NodeId,
        flags: DirtyFlags,
        cause: InvalidationCause,
    ) {
        if let Some(observation) = self.observation_mut() {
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
