//! Composable behavior state and paint-only motion for retained trees.

use std::{collections::BTreeSet, iter::successors};

use fret_render::{Color, Rect};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::input::{ChangeSource, CommitPolicy, CueTrigger, NavDirection};
use crate::layout::{Display, Overflow};
use crate::observe::InvalidationCause;
use crate::tree::{accessors, records};
use crate::value::update;
use crate::{DirtyFlags, NodeId, NodeStyle, PseudoState, Transform2d, TreeError, UiTree, UiValue};

records! {
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum KeepLifecycle { #[default] Keep, Release, Destroy, }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum LayerKind { Persistent, Popover, Menu, Modal, }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Interaction { Pointer, Focus, Restore, Activate, Read, Edit }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct Layer { pub root: NodeId, pub kind: LayerKind, pub anchor: Option<NodeId>, pub light_dismiss: bool, pub block_shortcuts: bool, pub hide_on_close: bool, }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum PlacementSide { Above, Below, Left, Right, }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum SelectionMode { #[default] Single, Multiple, }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum FocusCause { Pointer, Navigated, #[default] Programmatic, Restored, }
    #[derive(Default, Clone, Copy)]
    pub struct FocusRecovery { pub target: Option<NodeId>, }
    #[derive(Default, Clone, PartialEq, Eq)]
    pub enum NavTarget { #[default] Auto, Block, Node(NodeId), Key(SmolStr), }
    #[derive(Default)]
    pub struct NavNeighbors { pub up: NavTarget, pub down: NavTarget, pub left: NavTarget, pub right: NavTarget, }
    #[derive(Clone, Copy, PartialEq)]
    pub enum Curve { Linear, CubicBezier(f32, f32, f32, f32), Spring { response: f32, damping: f32 }, Steps(u16, bool), }
    #[derive(Clone, Copy, PartialEq)]
    pub struct TransitionSpec {
        /// Duration in seconds.
        pub duration: f32, pub curve: Curve,
    }
    #[derive(Clone, PartialEq)]
    pub struct KeyframeTrack {
        pub property: MotionProperty,
        /// Ordered offsets in `0..=1`, with paint-only values.
        pub frames: Vec<(f32, UiValue)>,
    }
    #[derive(Clone, PartialEq)]
    pub struct Animation {
        pub duration: f32, pub curve: Curve, pub looping: bool, pub essential: bool, pub tracks: Vec<KeyframeTrack>,
    }
    #[derive(Default)]
    pub struct FocusScope {
        pub trap: bool, pub remember_last: bool, pub tab_order: Vec<NodeId>, pub last_focused: Option<NodeId>,
    }
    #[derive(Default)]
    struct FocusRules { scope: Option<FocusScope>, recovery: Option<NodeId>, neighbors: Option<NavNeighbors> }
    #[derive(Default)]
    pub struct SelectionModel { pub mode: SelectionMode, selected: FxHashSet<RowKey>, anchor: Option<RowKey> }
    #[derive()]
    pub struct TransitionTrack { property: MotionProperty, spec: TransitionSpec, running: Option<([Sample; 2], f32)> }
    #[derive()]
    struct AnimationPlayer { animation: Animation, elapsed: f32, sampled: Option<(f32, bool)> }
    #[derive(Default)]
    struct NodeMotion { transitions: SmallVec<[TransitionTrack; 2]>, player: Option<AnimationPlayer> }
    #[derive(Default)]
    pub(crate) struct MotionState { reduced: bool, preference_revision: u64, nodes: FxHashMap<NodeId, NodeMotion>, active: BTreeSet<NodeId> }
    #[derive(Default)]
    pub struct LayerStack {
        // Persistent layers follow overlays in paint order.
        open: Vec<(Layer, Option<NodeId>)>,
        // Closed layers retain their routing boundary until removal.
        roots: FxHashMap<NodeId, bool>,
    }
    #[derive(Default)]
    pub(crate) struct FocusState {
        pub id: Option<NodeId>, cause: FocusCause, candidates: FxHashSet<NodeId>,
        rules: FxHashMap<NodeId, FocusRules>, history: SmallVec<[NodeId; 8]>,
    }
}

impl LayerKind {
    accessors! { fn traps_focus(self) -> bool = matches!(self, Self::Menu | Self::Modal); }
}

impl LayerStack {
    accessors! {
        pub fn paint_order(&self) -> impl DoubleEndedIterator<Item = Layer> + '_ = self.open.iter().map(|&(layer, _)| layer);
        pub fn contains(&self, root: NodeId) -> bool = self.roots.get(&root).copied().unwrap_or_default();
        pub fn is_layer_root(&self, root: NodeId) -> bool = self.roots.contains_key(&root);
        pub(crate) fn is_closed(&self, root: NodeId) -> bool = self.roots.get(&root) == Some(&false);
        pub fn top_overlay(&self) -> Option<Layer> = self.overlay(|_| true);
        pub(crate) fn input_scope(&self) -> Option<NodeId> = self.overlay(|l| l.block_shortcuts || l.kind.traps_focus()).map(|l| l.root);
        fn overlay(&self, matches: impl Fn(Layer) -> bool) -> Option<Layer> =
            self.paint_order().rfind(|l| l.kind != LayerKind::Persistent && matches(*l));
    }
}

/// Positions a popup on its preferred side, flips if that fits better, then shifts into the viewport.
pub fn compute_placement(
    anchor: Rect,
    size: [f32; 2],
    viewport: Rect,
    side: PlacementSide,
    gap: f32,
) -> (Rect, PlacementSide) {
    use PlacementSide::*;
    let (axis, before, opposite) = match side {
        Above => (1, true, Below),
        Below => (1, false, Above),
        Left => (0, true, Right),
        Right => (0, false, Left),
    };
    let clean = |rect| rect_axes(rect).map(|[start, len]| [finite(start), finite(len).max(0.0)]);
    let (anchor, viewport) = (clean(anchor), clean(viewport));
    let size = size.map(|v| finite(v).max(0.0));
    let [start, extent] = anchor[axis];
    let gap = finite(gap);
    let (near, far) = (start - size[axis] - gap, start + extent + gap);
    let (mut at, other) = if before { (near, far) } else { (far, near) };
    let overflow = |x| {
        axis_overflow(viewport[axis], [x, size[axis]])
            .into_iter()
            .sum::<f32>()
    };
    let mut side = side;
    if overflow(other) < overflow(at) {
        (at, side) = (other, opposite);
    }
    let [x, y] = std::array::from_fn(|i| {
        let [lo, span] = viewport[i];
        let wanted = if i == axis { at } else { anchor[i][0] };
        finite(wanted).max(lo).min(lo + (span - size[i]).max(0.0))
    });
    (Rect::new(x, y, size[0], size[1]), side)
}

accessors! {
    fn rect_axes(rect: Rect) -> [[f32; 2]; 2] = [[rect.x, rect.width], [rect.y, rect.height]];
    fn axis_overflow([origin, extent]: [f32; 2], [start, len]: [f32; 2]) -> [f32; 2] =
        [origin - start, start + len - origin - extent].map(|gap| gap.max(0.0));
    fn finite(value: f32) -> f32 = if value.is_finite() { value } else { 0.0 };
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
    pub fn select(&mut self, key: RowKey, ordered: &[RowKey], extend: bool, toggle: bool) {
        let multiple = self.mode == SelectionMode::Multiple;
        let toggle = multiple && toggle;
        if !toggle {
            self.selected.clear();
        }
        let index = |key: &RowKey| ordered.iter().position(|k| k == key);
        if multiple
            && extend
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

#[derive(Debug)]
pub struct RovingFocus;
impl RovingFocus {
    pub fn step<T: Copy + PartialEq>(
        order: &[T],
        current: Option<T>,
        backwards: bool,
        wrap: bool,
    ) -> Option<T> {
        let current = current.and_then(|id| order.iter().position(|&item| item == id));
        Self::step_index(order.len(), current, backwards, wrap).map(|i| order[i])
    }
    pub fn step_index(
        len: usize,
        index: Option<usize>,
        backwards: bool,
        wrap: bool,
    ) -> Option<usize> {
        let index = index.filter(|&index| index < len);
        let delta = if backwards { -1 } else { 1 };
        index
            .and_then(|i| i.checked_add_signed(delta))
            .filter(|&i| i < len)
            .or_else(|| {
                (len > 0 && (wrap || index.is_none())).then(|| if backwards { len - 1 } else { 0 })
            })
    }
}

#[derive(Debug)]
pub struct SpatialNav;
impl SpatialNav {
    /// Scores candidates by perpendicular band overlap, then by forward and lateral distances.
    pub fn score(from: Rect, to: Rect, direction: NavDirection) -> Option<(bool, f32)> {
        let project = |r: Rect| match direction {
            NavDirection::Right => (r.x, r.x + r.width, r.y, r.y + r.height),
            NavDirection::Left => (-r.x - r.width, -r.x, r.y, r.y + r.height),
            NavDirection::Down => (r.y, r.y + r.height, r.x, r.x + r.width),
            NavDirection::Up => (-r.y - r.height, -r.y, r.x, r.x + r.width),
        };
        let (a, b, c, d) = project(from);
        let (p, q, r, s) = project(to);
        if ![a, b, c, d, p, q, r, s].into_iter().all(f32::is_finite)
            || p.midpoint(q) <= a.midpoint(b)
        {
            return None;
        }
        let forward = (p - b).max(0.0);
        let lateral = c.midpoint(d) - r.midpoint(s);
        let score = forward * forward + lateral * lateral;
        score.is_finite().then_some((r >= d || c >= s, score))
    }
}

impl UiTree {
    accessors! {
        pub fn layers(&self) -> &LayerStack = &self.layers;
    }
    pub fn open_layer(&mut self, layer: Layer) -> Result<(), TreeError> {
        let id = layer.root;
        self.kind(id).ok_or(TreeError::MissingNode)?;
        if self.layers.contains(id) {
            return Ok(());
        }
        self.clear_pointer_hovers();
        self.layers.roots.insert(id, true);
        let entry = (layer, self.focused());
        let stack = &mut self.layers.open;
        let index = if layer.kind == LayerKind::Persistent {
            stack.len()
        } else {
            stack.partition_point(|(l, _)| l.kind != LayerKind::Persistent)
        };
        stack.insert(index, entry);
        self.layers_changed(id);
        if layer.kind.traps_focus() {
            self.focus_layer(id);
        }
        self.cancel_occluded_input();
        Ok(())
    }
    pub fn close_layer(&mut self, root: NodeId) -> bool {
        let index = self.layers.paint_order().position(|l| l.root == root);
        index
            .inspect(|&index| self.close_layer_at(index, true))
            .is_some()
    }
    fn close_layer_at(&mut self, index: usize, recover: bool) {
        let root = self.layers.open[index].0.root;
        let restore = self.focused_in(root).is_some() || self.layers.input_scope() == Some(root);
        self.clear_pointer_hovers();
        let (layer, target) = self.layers.open.remove(index);
        self.layers.roots.insert(root, false);
        for index in 0..self.layers.open.len() {
            if self.layers.open[index]
                .1
                .is_some_and(|id| self.is_within(id, root))
            {
                self.layers.open[index].1 = target;
            }
        }
        self.remove_subtree_input(root);
        self.layers_changed(root);
        if recover && restore {
            let target = target.filter(|&id| {
                self.can_interact_in(self.interaction_root(id), id, Interaction::Restore)
            });
            if target.is_none()
                && let Some(scope) = self.layers.input_scope()
            {
                self.focus_layer(scope);
            } else {
                self.focus_with_cause(target, FocusCause::Restored);
            }
        }
        if layer.hide_on_close
            && let Some(mut style) = self.style(root).cloned()
        {
            style.display = Display::None;
            let _ = self.set_style(root, style);
        }
    }
    fn layers_changed(&mut self, root: NodeId) {
        self.invalidate_paint_order();
        self.invalidate_affines();
        let dirty = DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y;
        self.invalidate(root, dirty, InvalidationCause::Interaction);
        self.reset_key_chord();
    }
    pub(crate) fn close_layers_in(&mut self, root: NodeId) {
        self.close_layers_where(
            |tree, id| successors(Some(id), |&id| tree.parent(id)).any(|id| id == root),
            true,
        );
    }
    fn close_layers_where(&mut self, matches: impl Fn(&Self, NodeId) -> bool, recover: bool) {
        while let Some(index) = self.layers.open.iter().rposition(|(layer, _)| {
            [Some(layer.root), layer.anchor]
                .into_iter()
                .flatten()
                .any(|id| matches(self, id))
        }) {
            self.close_layer_at(index, recover);
        }
    }

    /// Cancels sessions in recycled subtrees and recovers focus once, outside the entire batch.
    pub fn reset_interactive_subtrees(&mut self, roots: impl IntoIterator<Item = NodeId>) {
        let roots: SmallVec<[_; 8]> = roots
            .into_iter()
            .filter(|&id| self.kind(id).is_some())
            .collect();
        if roots.is_empty() {
            return;
        }
        let mut pending = roots.clone();
        let mut reset = FxHashSet::default();
        loop {
            while let Some(id) = pending.pop() {
                if reset.insert(id) {
                    pending.extend_from_slice(self.children(id));
                }
            }
            pending.extend(self.layers.paint_order().filter_map(|layer| {
                (layer.anchor.is_some_and(|anchor| reset.contains(&anchor))
                    && !reset.contains(&layer.root))
                .then_some(layer.root)
            }));
            if pending.is_empty() {
                break;
            }
        }
        let focused = self.focused().filter(|id| reset.contains(id));
        for &id in &reset {
            self.cancel_text_editing(id);
            self.reset_scroll(id);
        }
        if focused.is_some() {
            self.set_focus(None);
        }
        self.close_layers_where(|_, id| reset.contains(&id), false);
        for root in roots {
            self.remove_subtree_input(root);
        }
        if let Some(id) = focused {
            let unavailable = successors(Some(id), |&id| self.parent(id))
                .take_while(|id| reset.contains(id))
                .last()
                .unwrap_or(id);
            self.restore_focus(id, unavailable, |id| reset.contains(&id));
        }
    }
    accessors! {
        pub(crate) fn ancestors(&self, node: NodeId) -> impl Iterator<Item = NodeId> = successors(Some(node), |&id| self.route_parent(id));
        pub(crate) fn is_within(&self, node: NodeId, root: NodeId) -> bool = self.ancestors(node).any(|id| id == root);
        pub(crate) fn route_parent(&self, node: NodeId) -> Option<NodeId> = self.parent(node).filter(|_| !self.layers.is_layer_root(node));
        pub(crate) fn interaction_root(&self, id: NodeId) -> NodeId = self.input.root
            .filter(|&root| self.kind(root).is_some() && self.is_within(id, root))
            .unwrap_or_else(|| self.ancestors(id).last().unwrap_or(id));
        pub fn focused(&self) -> Option<NodeId> = self.focus.id;
        pub fn focus_cause(&self) -> FocusCause = self.focus.cause;
        pub fn focus_visible(&self) -> bool = self.focused().is_some_and(|id| self.pseudo_state(id).contains(PseudoState::FOCUS_VISIBLE));
        pub fn set_focus(&mut self, id: Option<NodeId>) -> () = self.focus_with_cause(id, FocusCause::Programmatic);
        pub(crate) fn focus_layer(&mut self, root: NodeId) -> () = {
            let remembered = self.focus_scope(root).and_then(|scope| scope.last_focused);
            let next = remembered.filter(|&id| self.is_focusable(id, root))
                .or_else(|| self.tab_candidate(root, None, false, true));
            self.focus_with_cause(next, FocusCause::Restored);
        };
        pub fn set_focus_scope(&mut self, id: NodeId, mut scope: FocusScope) -> () = {
            if scope.remember_last { scope.last_focused = self.focused_in(id).or(scope.last_focused); }
            if let Some(rules) = self.focus_rules_mut(id) { rules.scope = Some(scope); }
        };
        pub fn set_focus_recovery(&mut self, id: NodeId, recovery: FocusRecovery) -> () = {
            if let Some(rules) = self.focus_rules_mut(id) { rules.recovery = recovery.target; }
        };
        pub fn set_nav_neighbors(&mut self, id: NodeId, links: NavNeighbors) -> () = {
            if let Some(rules) = self.focus_rules_mut(id) { rules.neighbors = Some(links); }
        };
        fn focus_rules_mut(&mut self, id: NodeId) -> Option<&mut FocusRules> = {
            self.kind(id)?;
            Some(self.focus.rules.entry(id).or_default())
        };
        fn focus_scope(&self, id: NodeId) -> Option<&FocusScope> = self.focus.rules.get(&id)?.scope.as_ref();
        fn scopes(&self, id: NodeId) -> impl Iterator<Item = (NodeId, &FocusScope)> = self.ancestors(id).filter_map(|id| Some((id, self.focus_scope(id)?)));
    }
    pub(crate) fn update_focus_candidate(&mut self, id: NodeId) {
        if can_focus(&self.styles[id]) {
            self.focus.candidates.insert(id);
        } else {
            self.focus.candidates.remove(&id);
        }
    }
    pub(crate) fn focus_with_cause(&mut self, id: Option<NodeId>, cause: FocusCause) {
        let root = id.map(|id| self.interaction_root(id)).unwrap_or_default();
        self.focus_in(root, id, cause);
    }
    /// Focuses a target within the given surface and begins editing there when allowed.
    pub fn set_focus_in(&mut self, root: NodeId, id: NodeId) -> bool {
        self.focus_in(root, Some(id), FocusCause::Programmatic)
    }
    fn focus_in(&mut self, root: NodeId, id: Option<NodeId>, cause: FocusCause) -> bool {
        let intent = if cause == FocusCause::Restored {
            Interaction::Restore
        } else {
            Interaction::Focus
        };
        if id.is_some_and(|id| !self.can_interact_in(root, id, intent)) {
            return false;
        }
        let old = std::mem::replace(&mut self.focus.id, id);
        self.focus.cause = cause;
        let device = self.active_input_device();
        let visible = cause != FocusCause::Pointer && device.focus_visible();
        let source = if matches!(cause, FocusCause::Pointer | FocusCause::Navigated) {
            device.source()
        } else {
            ChangeSource::Programmatic
        };
        let changed = old != id;
        if changed {
            self.reset_key_chord();
            if let Some(old) = old {
                let focus = PseudoState::FOCUSED | PseudoState::FOCUS_VISIBLE;
                self.set_pseudo_state(old, focus, false);
                self.finish_text(old, Some(CommitPolicy::Blur), source);
                self.focus.history.retain(|id| *id != old);
                if self.focus.history.len() == 8 {
                    self.focus.history.remove(0);
                }
                self.focus.history.push(old);
            }
        }
        if let Some(id) = id {
            if changed {
                self.set_pseudo_state(id, PseudoState::FOCUSED, true);
                self.remember_focus(id);
                self.emit_cue(id, CueTrigger::Focus, source, self.center(id));
            }
            if changed || cause == FocusCause::Pointer {
                self.focus_text(root, id);
            }
            self.set_pseudo_state(id, PseudoState::FOCUS_VISIBLE, visible);
        }
        true
    }
    fn remember_focus(&mut self, id: NodeId) {
        let mut next = Some(id);
        while let Some(root) = next {
            next = self.route_parent(root);
            if let Some(FocusRules {
                scope: Some(scope), ..
            }) = self.focus.rules.get_mut(&root)
                && scope.remember_last
            {
                scope.last_focused = Some(id);
            }
        }
    }

    accessors! {
        /// Checks routed ancestry, active scopes, and edit permissions for an interaction.
        pub fn can_interact_in(&self, root: NodeId, id: NodeId, intent: Interaction) -> bool = {
            use crate::semantics::SemanticsFlags as F;
            let scope = match intent {
                Interaction::Pointer => self.layers.paint_order().rfind(|l| l.kind != LayerKind::Persistent || self.is_within(id, l.root)).map(|l| l.root),
                Interaction::Restore => self.keyboard_layer(Some(id)),
                _ => self.focus_trap_in(self.keyboard_layer(Some(id))),
            };
            let anchor = intent == Interaction::Activate && self.layers.top_overlay()
                .is_some_and(|l| l.kind == LayerKind::Menu && l.anchor == Some(id));
            let (mut reachable, mut scoped) = (false, scope.is_none() || anchor);
            let mut blocked = F::HIDDEN | F::DISABLED;
            blocked.set(F::READ_ONLY, intent == Interaction::Edit);
            !self.availability_flags(root).intersects(F::HIDDEN | F::DISABLED) && self.ancestors(id).all(|node| {
                reachable |= node == root || self.layers.contains(node);
                scoped |= scope == Some(node);
                !self.availability_flags(node).intersects(blocked)
            }) && reachable && scoped
        };
        pub(crate) fn focus_trap(&self) -> Option<NodeId> = self.focus_trap_in(self.keyboard_layer(self.focused()));
        fn keyboard_layer(&self, target: Option<NodeId>) -> Option<NodeId> = {
            let blocking = self.layers.input_scope()?;
            // A popover above a blocking layer can have its own focused controls.
            Some(self.layers.top_overlay().filter(|l| l.kind == LayerKind::Popover && !l.block_shortcuts
                && target.is_some_and(|id| self.is_within(id, l.root))).map_or(blocking, |l| l.root))
        };
        fn focus_trap_in(&self, layer: Option<NodeId>) -> Option<NodeId> = {
            self.focused().filter(|&id| layer.is_none_or(|scope| self.is_within(id, scope)))
                .filter(|&id| self.ancestors(id).all(|node| self.available_style(node).is_some()))
                .and_then(|id| self.scopes(id).find(|(_, scope)| scope.trap)).map(|(id, _)| id).or(layer)
        };
        fn available_style(&self, id: NodeId) -> Option<&NodeStyle> = self.style(id).filter(|_| {
            !self.availability_flags(id).intersects(crate::semantics::SemanticsFlags::HIDDEN | crate::semantics::SemanticsFlags::DISABLED)
        });
        fn is_focusable(&self, id: NodeId, root: NodeId) -> bool = self.style(id).is_some_and(can_focus)
            && self.is_within(id, root) && self.can_interact_in(root, id, Interaction::Focus);
        fn focused_in(&self, root: NodeId) -> Option<NodeId> = self.focused().filter(|&id| self.is_within(id, root));
        fn navigation(&self, root: NodeId) -> (NodeId, Option<NodeId>, bool) = {
            let trap = self.focus_trap();
            let scope = trap.unwrap_or(root);
            (scope, self.focused_in(scope), trap.is_some())
        };
        pub(crate) fn tab_focus(&mut self, root: NodeId, backwards: bool) -> bool = {
            let (scope, current, trap) = self.navigation(root);
            self.navigate_to(self.tab_candidate(scope, current, backwards, trap)) || trap
        };
        fn scroll_parent(&self, node: NodeId, scope: Option<NodeId>) -> Option<NodeId> = self.ancestors(node)
            .skip(1).take_while(|&id| Some(id) != scope).find(|&id| self.styles[id].overflow == Overflow::Scroll);
    }
    fn nearest_focus(
        &self,
        available: impl Fn(NodeId) -> bool,
        score: impl Fn(NodeId) -> Option<(bool, f32)>,
    ) -> Option<NodeId> {
        self.focus
            .candidates
            .iter()
            .copied()
            .filter(|&id| available(id) && can_focus(&self.styles[id]))
            .filter_map(|id| Some((score(id)?, id)))
            .min_by(|(a, lhs), (b, rhs)| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then(lhs.cmp(rhs)))
            .map(|(_, id)| id)
    }
    pub(crate) fn recover_focus(&mut self, unavailable: NodeId) {
        if let Some(old) = self.focused_in(unavailable) {
            self.restore_focus(old, unavailable, |_| false);
        }
    }
    /// Restores focus after a batch of interaction resets, skipping the reset targets.
    pub fn recover_reset_focus(&mut self, old: NodeId, reset: impl Fn(NodeId) -> bool) {
        if self.focused().is_none() {
            self.restore_focus(old, old, reset);
        }
    }
    fn restore_focus(&mut self, old: NodeId, unavailable: NodeId, reset: impl Fn(NodeId) -> bool) {
        let layer = self
            .layers
            .input_scope()
            .filter(|&id| !self.is_within(id, unavailable));
        let parent = self.route_parent(unavailable);
        let scope = parent
            .and_then(|id| self.scopes(id).next().map(|(id, _)| id))
            .or(layer)
            .or_else(|| self.ancestors(unavailable).last());
        let allowed = |id| {
            !reset(id)
                && !self.is_within(id, unavailable)
                && scope.is_none_or(|scope| self.is_within(id, scope))
                && self.can_interact_in(self.interaction_root(id), id, Interaction::Restore)
        };
        let explicit = self.focus.rules.get(&old).and_then(|r| r.recovery);
        let [x, y] = self.center(old);
        let distance = |id| {
            let [cx, cy] = self.center(id);
            Some((false, (cx - x).powi(2) + (cy - y).powi(2)))
        };
        let next = explicit
            .filter(|&id| allowed(id))
            .or_else(|| self.nearest_focus(allowed, distance))
            .or_else(|| {
                self.focus
                    .history
                    .iter()
                    .rev()
                    .copied()
                    .find(|&id| allowed(id))
            });
        self.focus_with_cause(next, FocusCause::Restored);
    }
    pub(crate) fn remove_focus_node(&mut self, id: NodeId) {
        self.layers.roots.remove(&id);
        self.focus.candidates.remove(&id);
        self.focus.rules.remove(&id);
        self.focus.history.retain(|old| *old != id);
    }
    fn walk_tab(&self, id: NodeId, visit: &mut impl FnMut(NodeId, i32, bool)) {
        let Some(style) = self.available_style(id) else {
            return;
        };
        let rank = tab_rank(style);
        if let Some(scope) = self.focus_scope(id)
            && !scope.tab_order.is_empty()
        {
            for &child in scope
                .tab_order
                .iter()
                .filter(|&&child| self.is_focusable(child, id))
            {
                visit(child, rank, true);
            }
        } else {
            visit(id, rank, can_focus(style));
            for child in self.inline_children(id) {
                self.walk_tab(child, visit);
            }
        }
    }
    fn tab_candidate(
        &self,
        scope: NodeId,
        current: Option<NodeId>,
        backwards: bool,
        wrap: bool,
    ) -> Option<NodeId> {
        let rank_of = |id| tab_rank(&self.styles[id]);
        let current_rank = current.map(|id| {
            let authored = self.scopes(id).find(|(_, s)| s.tab_order.contains(&id));
            rank_of(authored.map_or(id, |(root, _)| root))
        });
        let mut best = None;
        let mut passed_current = false;
        self.walk_tab(scope, &mut |id, rank, focusable| {
            let here = current == Some(id);
            passed_current |= here;
            let wraps = here
                || current_rank
                    .is_some_and(|old| (rank > old || rank == old && passed_current) == backwards);
            let key = (wraps, if backwards { -rank } else { rank });
            if focusable
                && (wrap || !wraps)
                && best.is_none_or(|(other, _)| key < other || backwards && key == other)
            {
                best = Some((key, id));
            }
        });
        best.map(|(_, id)| id)
    }
    pub(crate) fn spatial_focus(&mut self, root: NodeId, direction: NavDirection) -> bool {
        let (scope, current, trap) = self.navigation(root);
        let Some(from) = current else {
            return self.navigate_to(self.tab_candidate(scope, None, false, true)) || trap;
        };
        let mut cursor = from;
        for _ in 0..4 {
            let Some(links) = self
                .focus
                .rules
                .get(&cursor)
                .and_then(|r| r.neighbors.as_ref())
            else {
                break;
            };
            let link = match direction {
                NavDirection::Up => &links.up,
                NavDirection::Down => &links.down,
                NavDirection::Left => &links.left,
                NavDirection::Right => &links.right,
            };
            let target = match link {
                NavTarget::Auto => break,
                NavTarget::Block => return true,
                NavTarget::Node(id) => Some(*id),
                NavTarget::Key(key) => self
                    .focus
                    .candidates
                    .iter()
                    .copied()
                    .filter(|&id| self.key(id) == Some(key) && self.is_within(id, scope))
                    .min(),
            };
            let Some(target) = target.filter(|&id| id != from && self.is_within(id, scope)) else {
                break;
            };
            if self.is_focusable(target, scope) {
                return self.navigate_to(Some(target));
            }
            cursor = target;
        }
        let from_bounds = self.visual_bounds(from).unwrap_or_default();
        let search = |root| {
            self.nearest_focus(
                |id| id != from && self.is_focusable(id, root),
                |id| SpatialNav::score(from_bounds, self.visual_bounds(id)?, direction),
            )
        };
        let next = self
            .scroll_parent(from, Some(scope))
            .and_then(search)
            .or_else(|| search(scope));
        self.navigate_to(next) || trap
    }
    fn navigate_to(&mut self, next: Option<NodeId>) -> bool {
        let Some(next) = next else { return false };
        self.focus_with_cause(Some(next), FocusCause::Navigated);
        let mut node = next;
        while let Some(id) = self.scroll_parent(node, None) {
            node = id;
            let Some(item_world) = self.node_to_surface(next) else {
                break;
            };
            let Some(view_inverse) = self.node_inverse(id) else {
                continue;
            };
            let view = rect_axes(self.bounds[id]);
            let item = rect_axes(view_inverse.compose(item_world).bounds(self.bounds[next]));
            let delta = std::array::from_fn(|i| {
                let [before, after] = axis_overflow(view[i], item[i]);
                if before > 0.0 { -before } else { after }
            });
            self.scroll_by(id, delta, true);
        }
        true
    }
}

accessors! {
    fn tab_rank(style: &NodeStyle) -> i32 = style.tab_index.filter(|&i| i > 0).unwrap_or(i32::MAX);
    fn can_focus(style: &NodeStyle) -> bool = style.tab_index.map_or(style.focusable, |index| index >= 0);
    pub(crate) fn accepts_focus(style: &NodeStyle) -> bool = style.focusable || can_focus(style);
}

impl Curve {
    pub fn sample(self, progress: f32) -> f32 {
        let p = progress.max(0.0);
        if p >= 1.0 {
            return 1.0;
        }
        let sample = match self {
            Self::Linear => p,
            Self::CubicBezier(..) if p == 0.0 => 0.0,
            Self::CubicBezier(x1, y1, x2, y2) => {
                let bezier = |t: f32, a, b| {
                    let u = 1.0 - t;
                    3.0 * u * t * (u * a + t * b) + t * t * t
                };
                let [x1, x2] = [x1, x2].map(|x| x.clamp(0.0, 1.0));
                let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
                for _ in 0..16 {
                    let t = lo.midpoint(hi);
                    if bezier(t, x1, x2) < p {
                        lo = t;
                    } else {
                        hi = t;
                    }
                }
                bezier(lo.midpoint(hi), y1, y2)
            }
            Self::Spring { response, damping } => SpringSolver::solve(p, response, damping),
            Self::Steps(count, jump_start) => {
                let steps = f32::from(count.max(1));
                ((p * steps).floor() + if jump_start { 1.0 } else { 0.0 }) / steps
            }
        };
        if sample.is_finite() { sample } else { p }
    }
}

#[derive(Debug)]
pub struct SpringSolver;
impl SpringSolver {
    /// Unit step response with zero initial velocity. `response` is the undamped period.
    pub fn solve(time: f32, response: f32, damping: f32) -> f32 {
        let t = time.max(0.0) * std::f32::consts::TAU / response.max(0.0001);
        let z = damping.max(0.0);
        if (z - 1.0).abs() <= 0.0001 {
            return 1.0 - (-t).exp() * (1.0 + t);
        }
        let w = (1.0 - z * z).abs().sqrt();
        if z < 1.0 {
            let (sin, cos) = (w * t).sin_cos();
            return 1.0 - (-z * t).exp() * (cos + z * sin / w);
        }
        let fast = z + w;
        let slow = fast.recip();
        1.0 - (fast * (-slow * t).exp() - slow * (-fast * t).exp()) / (2.0 * w)
    }
}

type Sample = [f32; 4];

enum Channel<'a> {
    Color(&'a mut Color),
    Number(&'a mut f32),
}

impl Channel<'_> {
    fn read(&self) -> Sample {
        match self {
            Self::Color(c) => [c.r, c.g, c.b, c.a],
            Self::Number(n) => scalar(**n),
        }
    }
    fn write(self, [r, g, b, a]: Sample) -> bool {
        match self {
            Self::Color(slot) => update(slot, Color::from_linear(r, g, b, a.clamp(0.0, 1.0))),
            Self::Number(slot) => update(slot, r),
        }
    }
}

accessors! {
    fn scalar(number: f32) -> Sample = [number, 0.0, 0.0, 0.0];
    fn mix(from: Sample, to: Sample, t: f32) -> Sample = std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t);
    fn valid_duration(duration: f32) -> bool = duration.is_finite() && duration > 0.0;
}

macro_rules! motion_properties {
    (colors { $($color:ident : $rgb:ident => $names:pat,)* }
     spatial { $($spatial:ident : $axis:ident $([$index:literal])? => $name:literal,)* }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum MotionProperty { $($color,)* Opacity, $($spatial,)* }

        impl MotionProperty {
            pub fn from_name(name: &str) -> Option<Self> {
                Some(match name {
                    $($names => Self::$color,)*
                    "opacity" => Self::Opacity,
                    $($name => Self::$spatial,)*
                    _ => return None,
                })
            }
            pub(crate) fn spatial(self) -> bool { matches!(self, $(Self::$spatial)|*) }
            fn style(self, s: &mut NodeStyle) -> Option<Channel<'_>> {
                match self {
                    $(Self::$color => Some(Channel::Color(&mut s.$rgb)),)*
                    Self::Opacity => Some(Channel::Number(&mut s.opacity)),
                    _ => None,
                }
            }
            fn transform(self, t: &mut Transform2d) -> Option<Channel<'_>> {
                match self {
                    $(Self::$spatial => Some(Channel::Number(&mut t.$axis $([$index])?)),)*
                    _ => None,
                }
            }
            fn value(self, value: &UiValue) -> Option<Sample> {
                match (self, value) {
                    ($(Self::$color)|*, UiValue::Color(c)) => Some([c.r, c.g, c.b, c.a]),
                    ($(Self::$color)|*, _) => None,
                    (_, UiValue::Null) if self.spatial() => Some(self.transform(&mut Transform2d::default())?.read()),
                    _ => value.pixel_scalar().map(scalar),
                }
            }
        }
    };
}

motion_properties! {
    colors {
        Background: background => "background" | "bg",
        BorderColor: border_color => "border-color",
        TextColor: text_color => "color" | "text-color",
        Tint: tint => "tint",
    }
    spatial {
        TranslateX: translate[0] => "translate-x",
        TranslateY: translate[1] => "translate-y",
        ScaleX: scale[0] => "scale-x",
        ScaleY: scale[1] => "scale-y",
        Rotation: rotation => "rotation",
    }
}

impl MotionProperty {
    fn clamp(self, mut value: Sample) -> Sample {
        if self == Self::Opacity {
            value[0] = finite(value[0]).clamp(0.0, 1.0);
        }
        value
    }
}

impl TransitionTrack {
    accessors! {
        fn duration(&self, reduced: bool) -> f32 = match reduced {
            false => self.spec.duration,
            true if self.property.spatial() => 0.0,
            true => self.spec.duration.min(0.1),
        };
    }
    fn retarget(&mut self, from: Sample, to: Sample, reduced: bool) -> bool {
        let to = self.property.clamp(to);
        if self.running.is_some_and(|(values, _)| values[1] == to) {
            return true;
        }
        let enabled = from != to && self.duration(reduced) > 0.0;
        self.running = enabled.then_some(([from, to], 0.0));
        enabled
    }
    fn tick(&mut self, dt: f32, reduced: bool) -> Option<Sample> {
        let ([from, to], elapsed) = self.running?;
        let elapsed = elapsed + dt;
        let duration = self.duration(reduced);
        self.running = (elapsed < duration).then_some(([from, to], elapsed));
        Some(self.running.map_or(to, |_| {
            mix(from, to, self.spec.curve.sample(elapsed / duration))
        }))
    }
}

impl AnimationPlayer {
    accessors! {
        fn running(&self, reduced: bool) -> bool = if self.animation.looping {
            !reduced || self.animation.essential
        } else { self.elapsed < self.animation.duration };
    }
    fn tick(&mut self, tree: &mut UiTree, id: NodeId, dt: f32) -> bool {
        let a = &self.animation;
        let reduced = tree.motion.reduced && !a.essential;
        let held = reduced && a.looping;
        self.elapsed = match (held, a.looping) {
            (true, _) => self.elapsed,
            (_, true) => (self.elapsed + dt.rem_euclid(a.duration)).rem_euclid(a.duration),
            _ => (self.elapsed + dt).min(a.duration),
        };
        let at = if held { 0.0 } else { self.elapsed / a.duration };
        let mut busy = self.running(tree.motion.reduced);
        if self.sampled.replace((at, reduced)) != Some((at, reduced)) {
            for track in &a.tracks {
                let t = if reduced && !a.looping && track.property.spatial() {
                    1.0
                } else {
                    at
                };
                if let Some(value) = track.sample(t, a.curve) {
                    busy |= tree.apply_motion(id, track.property, value, false);
                }
            }
        }
        busy
    }
}

impl MotionState {
    fn retarget(&mut self, id: NodeId, prop: MotionProperty, from: Sample, to: Sample) -> bool {
        let transition = self
            .nodes
            .get_mut(&id)
            .and_then(|n| n.transitions.iter_mut().find(|t| t.property == prop));
        let active = transition.is_some_and(|t| t.retarget(from, to, self.reduced));
        if active {
            self.active.insert(id);
        }
        active
    }
    fn retarget_all<T>(
        &mut self,
        id: NodeId,
        old: &mut T,
        new: &mut T,
        get: for<'a> fn(MotionProperty, &'a mut T) -> Option<Channel<'a>>,
    ) {
        let transitions = self
            .nodes
            .get_mut(&id)
            .into_iter()
            .flat_map(|node| &mut node.transitions);
        for transition in transitions {
            let prop = transition.property;
            if let (Some(old), Some(new)) = (get(prop, old), get(prop, new))
                && transition.retarget(old.read(), new.read(), self.reduced)
            {
                new.write(old.read());
                self.active.insert(id);
            }
        }
    }
    pub(crate) fn retarget_style(&mut self, id: NodeId, old: &mut NodeStyle, new: &mut NodeStyle) {
        new.opacity = finite(new.opacity).clamp(0.0, 1.0);
        self.retarget_all(id, old, new, MotionProperty::style);
    }
    accessors! {
        pub(crate) fn retarget_transform(&mut self, id: NodeId, mut old: Transform2d, new: &mut Transform2d) -> () =
            self.retarget_all(id, &mut old, new, MotionProperty::transform);
        pub(crate) fn remove(&mut self, id: NodeId) -> () = { self.nodes.remove(&id); self.active.remove(&id); };
    }
}

impl UiTree {
    accessors! {
        pub fn reduced_motion(&self) -> bool = self.motion.reduced;
        pub fn motion_preference_revision(&self) -> u64 = self.motion.preference_revision;
        /// Reports motion that still needs frame ticks under the current motion preference.
        pub fn has_active_animations(&self) -> bool = self.motion.active.iter().any(|id| {
            let node = &self.motion.nodes[id];
            node.transitions.iter().any(|track| track.running.is_some())
                || node.player.as_ref().is_some_and(|player| player.running(self.motion.reduced))
        });
        pub fn set_reduced_motion(&mut self, reduced: bool) -> () = {
            if update(&mut self.motion.reduced, reduced) {
                self.motion.preference_revision = crate::tree::next_identity();
                self.tick_animations(0.0);
            }
        };
        pub(crate) fn animate_property(&mut self, id: NodeId, prop: MotionProperty, value: &UiValue) -> bool =
            prop.value(value).is_some_and(|value| self.apply_motion(id, prop, value, true));
    }
    pub fn set_transitions(&mut self, id: NodeId, specs: &[(MotionProperty, TransitionSpec)]) {
        if self.kind(id).is_none() || specs.is_empty() && !self.motion.nodes.contains_key(&id) {
            return;
        }
        let node = self.motion.nodes.entry(id).or_default();
        let mut old = std::mem::take(&mut node.transitions);
        for &(property, spec) in specs
            .iter()
            .filter(|(_, spec)| valid_duration(spec.duration))
        {
            let index = old.iter().position(|t| t.property == property);
            let running = index.and_then(|i| old.swap_remove(i).running);
            node.transitions.push(TransitionTrack {
                property,
                spec,
                running,
            });
        }
        let empty = node.transitions.is_empty() && node.player.is_none();
        for track in old {
            if let Some((values, _)) = track.running {
                self.apply_motion(id, track.property, values[1], false);
            }
        }
        if empty {
            self.motion.remove(id);
        }
    }
    pub fn set_animation(&mut self, id: NodeId, animation: Option<Animation>) {
        if self.kind(id).is_none() {
            return;
        }
        let animation = animation.filter(|a| valid_duration(a.duration));
        let current = self.motion.nodes.get(&id).and_then(|n| n.player.as_ref());
        if current.map(|p| &p.animation) == animation.as_ref() {
            return;
        }
        let player = animation.map(|animation| {
            let mut player = AnimationPlayer {
                animation,
                elapsed: 0.0,
                sampled: None,
            };
            player.tick(self, id, 0.0);
            self.motion.active.insert(id);
            player
        });
        self.motion.nodes.entry(id).or_default().player = player;
    }
    /// Advances running motion and reports whether the frame changed or motion remains active.
    pub fn tick_animations(&mut self, delta_seconds: f32) -> bool {
        let mut nodes = std::mem::take(&mut self.motion.nodes);
        let mut active = std::mem::take(&mut self.motion.active);
        let (dt, reduced) = (finite(delta_seconds).max(0.0), self.reduced_motion());
        let mut busy = false;
        active.retain(|&id| {
            let node = nodes.get_mut(&id).expect("active motion");
            let mut running = false;
            for transition in &mut node.transitions {
                if let Some(value) = transition.tick(dt, reduced) {
                    busy |= self.apply_motion(id, transition.property, value, false);
                    running |= transition.running.is_some();
                }
            }
            // Timelines win over transitions on the same node.
            busy |= node.player.as_mut().is_some_and(|p| p.tick(self, id, dt));
            busy |= running;
            node.player.is_some() || running
        });
        self.motion.nodes = nodes;
        self.motion.active = active;
        busy
    }
    fn apply_motion(
        &mut self,
        id: NodeId,
        prop: MotionProperty,
        value: Sample,
        retarget: bool,
    ) -> bool {
        let mut transform = self.transform(id).unwrap_or_default();
        let channel = prop
            .transform(&mut transform)
            .or_else(|| prop.style(self.styles.get_mut(id)?));
        let Some(channel) = channel else { return false };
        if retarget && self.motion.retarget(id, prop, channel.read(), value) {
            return true;
        }
        if retarget && !prop.spatial() || !channel.write(prop.clamp(value)) {
            return false;
        }
        if prop.spatial() {
            return self.write_transform(id, transform);
        }
        self.mark_dirty(id, DirtyFlags::PAINT);
        true
    }
}

impl KeyframeTrack {
    fn sample(&self, at: f32, curve: Curve) -> Option<Sample> {
        let i = self.frames.partition_point(|(time, _)| *time <= at);
        let (start, from) = self.frames.get(i.saturating_sub(1))?;
        let from = self.property.value(from)?;
        if let Some((end, to)) = self.frames.get(i)
            && at > *start
            && end > start
        {
            let t = curve.sample((at - start) / (end - start));
            return Some(mix(from, self.property.value(to)?, t));
        }
        Some(from)
    }
}
