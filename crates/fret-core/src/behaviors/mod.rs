//! Composable behavior state and paint-only motion for retained trees.

pub mod edit_session;
mod focus;
mod layers;
mod motion;
mod placement;
pub mod scope;
pub mod selection;
pub mod tooltip;
pub mod wake;

pub use edit_session::{
    ControlledValue, CoreEditProposal, EditAddress, EditSession, TransactionSink,
    TransactionTargetStatus, WriterAuthority,
};
pub use focus::{
    ControllerGlyphFamily, FocusCause, FocusDirection, FocusRecovery, FocusScope, FocusStep,
    Interaction, NavNeighbors, NavTarget, NavTrap, RovingFocus, SpatialNav,
};
pub use focus::{LogicalFocusRestore, LogicalFocusRow};
pub use layers::{
    DismissAttempt, DismissReason, DomainHit, DomainHitRegistration, Layer, LayerKind, LayerStack,
    MountTimer, OutsidePressPolicy, PortalClip, PortalHost, PortalModal,
};
pub use motion::{
    Animation, AnimationDirection, AnimationFill, AnimationIterations, AnimationMarker, Curve,
    FlipState, KeyframeError, KeyframeTrack, MarkerEvent, MaterialParam, MotionProperty,
    SpringState, TransitionSpec,
};
#[cfg(any(test, feature = "test-support"))]
pub(crate) use placement::LayerFit;
pub(crate) use placement::PlacementConstraints;
pub use placement::{
    PlacedLayer, Placement, PlacementAdjustments, PlacementAlign, PlacementSide, PlacementSize,
    PlacementTarget, compute_placement,
};
pub use scope::{
    InputRoutePolicy, PopupHopCredential, RoutingVerdict, ScopeId, ScopeKind, ScopePolicy,
    ScopeTree,
};
pub use selection::{
    CollectionTopology, ItemEligibility, NavDelegate, SeatSelectionCursor, SelectionCore,
    SelectionDelta,
};

pub(crate) use focus::FocusState;
pub(crate) use motion::MotionState;
pub use tooltip::Tooltip;

use std::{borrow::Borrow, hash::Hash};

use fret_render::Rect;
use rustc_hash::FxHashSet;
use smol_str::SmolStr;

use crate::tree::{accessors, records};

records! {
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum KeepLifecycle { #[default] Keep, Release, Destroy, }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum SelectionMode { #[default] Single, Multiple, }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum SelectionOp { Replace, Toggle, Extend, }
}

pub type RowKey = SmolStr;

#[derive(Debug)]
pub struct SelectionModel<Key = RowKey> {
    pub mode: SelectionMode,
    selected: FxHashSet<Key>,
    anchor: Option<Key>,
}

impl<Key: Eq + Hash + Clone> Default for SelectionModel<Key> {
    fn default() -> Self {
        Self::new(SelectionMode::default())
    }
}

impl<Key: Eq + Hash + Clone> SelectionModel<Key> {
    accessors! {
        pub fn new(mode: SelectionMode) -> Self = Self { mode, selected: FxHashSet::default(), anchor: None };
        pub fn iter(&self) -> impl Iterator<Item = &Key> = self.selected.iter();
        pub fn len(&self) -> usize = self.selected.len();
        pub fn is_empty(&self) -> bool = self.selected.is_empty();
        pub fn anchor(&self) -> Option<&Key> = self.anchor.as_ref();
        pub fn clear(&mut self) -> () = { self.selected.clear(); self.anchor = None; };
    }

    pub fn contains<Query: Eq + Hash + ?Sized>(&self, key: &Query) -> bool
    where
        Key: Borrow<Query>,
    {
        self.selected.contains(key)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&Key) -> bool)
    where
        Key: Ord,
    {
        self.selected.retain(&mut keep);
        if self.anchor.as_ref().is_some_and(|anchor| !keep(anchor)) {
            self.anchor = self.selected.iter().min().cloned();
        }
    }

    pub fn select(&mut self, key: Key, ordered: &[Key], op: SelectionOp) {
        let multiple = self.mode == SelectionMode::Multiple;
        let toggle = multiple && op == SelectionOp::Toggle;
        if !toggle {
            self.selected.clear();
        }
        let index = |key: &Key| ordered.iter().position(|candidate| candidate == key);
        if multiple
            && op == SelectionOp::Extend
            && let (Some(a), Some(b)) = (self.anchor.as_ref().and_then(index), index(&key))
        {
            self.selected
                .extend(ordered[a.min(b)..=a.max(b)].iter().cloned());
            return;
        }
        self.anchor = Some(key.clone());
        if !toggle || !self.selected.remove(&key) {
            self.selected.insert(key);
        }
    }

    /// Replaces a multiple selection with a known range while preserving its anchor.
    pub fn extend_to(&mut self, key: Key, range: impl IntoIterator<Item = Key>) {
        if self.mode == SelectionMode::Multiple && self.anchor.is_some() {
            self.selected.clear();
            self.selected.extend(range);
            self.selected.insert(key);
        } else {
            self.select(key, &[], SelectionOp::Replace);
        }
    }
}

accessors! {
    fn rect_axes(rect: Rect) -> [[f32; 2]; 2] = [[rect.x, rect.width], [rect.y, rect.height]];
    fn axis_overflow([origin, extent]: [f32; 2], [start, len]: [f32; 2]) -> [f32; 2] =
        [origin - start, start + len - origin - extent].map(|gap| gap.max(0.0));
    fn finite(value: f32) -> f32 = if value.is_finite() { value } else { 0.0 };
}
