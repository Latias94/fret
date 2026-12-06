//! Logical boundaries for input arbitration, focus, and commands.

use super::NavTrap;
use crate::{NodeId, OccupantId, TreeId};

/// A boundary registration issued by the scope tree of one [`TreeId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    Surface,
    Mount,
    Portal,
    Overlay,
    FocusScope,
    KeyContext,
    ActiveStack,
}

/// Determines when the host may route input to its engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputRoutePolicy {
    #[default]
    UiOnly,
    UiThenEngine,
    EngineOnly,
}

/// Independent routing rules of a registered scope boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScopePolicy {
    pub traps_tab: bool,
    pub dir_nav: NavTrap,
    /// Contains pointer routing within the boundary.
    pub pointer: bool,
    /// Contains wheel routing within the boundary.
    pub wheel: bool,
    /// Participates in routed dismissal.
    pub dismiss: bool,
    /// Contains shortcut routing within the boundary.
    pub shortcut: bool,
    pub input_route_policy: InputRoutePolicy,
}

/// The single owner or outcome chosen for a routed input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingVerdict {
    Ime,
    Capture,
    ChordPrefix,
    Command,
    ControlDefault,
    PassToEngine,
    CleanupOnly,
}

/// Host-issued credential for one native popup presentation. Validate each hop along
/// the popup chain against its current presentation, opening, and live logical opener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopupHopCredential {
    pub presented: bool,
    pub tree: TreeId,
    pub surface_root: NodeId,
    pub logical_opener: OccupantId,
    /// Each presentation has its own generation, including when the same occupant reopens.
    pub opening_generation: u64,
}

/// Per-tree index for registered scope boundaries. Ordinary nodes use retained ancestry.
#[derive(Debug, Default)]
pub struct ScopeTree {
    _private: (),
}
