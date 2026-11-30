//! Composable behavior state and paint-only motion for retained trees.

mod focus;
mod layers;
mod motion;
mod placement;
pub mod tooltip;

pub use focus::{
    FocusCause, FocusDirection, FocusRecovery, FocusScope, FocusStep, Interaction, NavNeighbors,
    NavTarget, RovingFocus, SpatialNav,
};
pub use layers::{Layer, LayerKind, LayerStack};
pub use motion::{
    Animation, AnimationDirection, AnimationFill, AnimationIterations, Curve, KeyframeError,
    KeyframeTrack, MotionProperty, SpringState, TransitionSpec,
};
pub use placement::{
    Placement, PlacementAdjustments, PlacementAlign, PlacementSide, compute_placement,
};

pub(crate) use focus::FocusState;
pub(crate) use motion::MotionState;
pub use tooltip::Tooltip;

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
    #[derive(Default)]
    pub struct SelectionModel { pub mode: SelectionMode, selected: FxHashSet<RowKey>, anchor: Option<RowKey> }
}

pub type RowKey = SmolStr;

impl SelectionModel {
    accessors! {
        pub fn new(mode: SelectionMode) -> Self = Self { mode, ..Self::default() };
        pub fn contains(&self, key: &str) -> bool = self.selected.contains(key);
        pub fn iter(&self) -> impl Iterator<Item = &RowKey> = self.selected.iter();
        pub fn len(&self) -> usize = self.selected.len();
        pub fn is_empty(&self) -> bool = self.selected.is_empty();
        pub fn anchor(&self) -> Option<&RowKey> = self.anchor.as_ref();
        pub fn clear(&mut self) -> () = { self.selected.clear(); self.anchor = None; };
    }
    pub fn select(&mut self, key: RowKey, ordered: &[RowKey], op: SelectionOp) {
        let multiple = self.mode == SelectionMode::Multiple;
        let toggle = multiple && op == SelectionOp::Toggle;
        if !toggle {
            self.selected.clear();
        }
        let index = |key: &RowKey| ordered.iter().position(|k| k == key);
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
}

accessors! {
    fn rect_axes(rect: Rect) -> [[f32; 2]; 2] = [[rect.x, rect.width], [rect.y, rect.height]];
    fn axis_overflow([origin, extent]: [f32; 2], [start, len]: [f32; 2]) -> [f32; 2] =
        [origin - start, start + len - origin - extent].map(|gap| gap.max(0.0));
    fn finite(value: f32) -> f32 = if value.is_finite() { value } else { 0.0 };
}
