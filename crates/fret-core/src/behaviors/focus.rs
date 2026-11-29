use std::iter::successors;

use fret_render::Rect;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{LayerKind, axis_overflow, rect_axes};
use crate::{
    NodeId, NodeStyle, PseudoState, UiTree,
    input::{ChangeSource, CommitPolicy, CueTrigger, NavDirection},
    layout::Overflow,
    tree::{accessors, records},
};

records! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Interaction { Pointer, Focus, Restore, Activate, Read, Edit }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum FocusCause { Pointer, Navigated, #[default] Programmatic, Restored, }
    #[derive(Default, Clone, Copy)]
    pub struct FocusRecovery { pub target: Option<NodeId>, }
    #[derive(Default, Clone, PartialEq, Eq)]
    pub enum NavTarget { #[default] Auto, Block, Node(NodeId), Key(SmolStr), }
    #[derive(Default)]
    pub struct NavNeighbors { pub up: NavTarget, pub down: NavTarget, pub left: NavTarget, pub right: NavTarget, }
    #[derive(Default)]
    pub struct FocusScope {
        pub trap: bool, pub remember_last: bool, pub tab_order: Vec<NodeId>, pub last_focused: Option<NodeId>,
    }
    #[derive(Default)]
    struct FocusRules { scope: Option<FocusScope>, recovery: Option<NodeId>, neighbors: Option<NavNeighbors> }
    #[derive(Default)]
    pub(crate) struct FocusState {
        pub id: Option<NodeId>, cause: FocusCause, candidates: FxHashSet<NodeId>,
        rules: FxHashMap<NodeId, FocusRules>, history: SmallVec<[NodeId; 8]>,
    }
}

#[derive(Debug)]
pub struct RovingFocus;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusDirection {
    Forward,
    Backward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusStep {
    pub direction: FocusDirection,
    pub wrap: bool,
}

impl RovingFocus {
    pub fn step<T: Copy + PartialEq>(
        order: &[T],
        current: Option<T>,
        step: FocusStep,
    ) -> Option<T> {
        let current = current.and_then(|id| order.iter().position(|&item| item == id));
        Self::step_index(order.len(), current, step).map(|i| order[i])
    }
    pub fn step_index(len: usize, index: Option<usize>, step: FocusStep) -> Option<usize> {
        let index = index.filter(|&index| index < len);
        let backwards = step.direction == FocusDirection::Backward;
        let delta = if backwards { -1 } else { 1 };
        index
            .and_then(|i| i.checked_add_signed(delta))
            .filter(|&i| i < len)
            .or_else(|| {
                (len > 0 && (step.wrap || index.is_none()))
                    .then(|| if backwards { len - 1 } else { 0 })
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
        pub(crate) fn ancestors(&self, node: NodeId) -> impl Iterator<Item = NodeId> = successors(Some(node), |&id| self.route_parent(id));
        pub(crate) fn is_within(&self, node: NodeId, root: NodeId) -> bool = self.ancestors(node).any(|id| id == root);
        pub(crate) fn route_parent(&self, node: NodeId) -> Option<NodeId> = self.parent(node).filter(|_| !self.layers.is_layer_root(node));
        pub(crate) fn routed_root(&self, id: NodeId) -> NodeId = self.ancestors(id).last().unwrap_or(id);
        pub(crate) fn interaction_root(&self, id: NodeId) -> NodeId = self.input.root.unwrap_or_else(|| {
            let root = self.routed_root(id);
            self.layers.surface(root).unwrap_or(root)
        });
        pub fn focused(&self) -> Option<NodeId> = self.focus.id;
        pub fn focus_cause(&self) -> FocusCause = self.focus.cause;
        pub fn focus_visible(&self) -> bool = self.focused().is_some_and(|id| self.pseudo_state(id).contains(PseudoState::FOCUS_VISIBLE));
        pub fn set_focus(&mut self, id: Option<NodeId>) -> () = {
            let root = id.map(|id| self.interaction_root(id)).unwrap_or_default();
            self.focus_in(root, id, FocusCause::Programmatic);
        };
        pub(crate) fn focus_layer(&mut self, surface: NodeId, scope: NodeId, allowed: impl Fn(NodeId) -> bool) -> () = {
            let eligible = |id| allowed(id) && self.can_interact_in(surface, id, Interaction::Restore);
            let remembered = self.focus_scope(scope).and_then(|scope| scope.last_focused);
            let next = remembered.filter(|&id| self.is_focusable(id, scope, surface) && eligible(id))
                .or_else(|| self.tab_candidate(scope, None, false, true, eligible));
            self.focus_in(surface, next, FocusCause::Restored);
        };
        pub fn set_focus_scope(&mut self, id: NodeId, mut scope: Option<FocusScope>) -> () = {
            if let Some(scope) = scope.as_mut().filter(|scope| scope.remember_last) {
                scope.last_focused = self.focused_in(id).or(scope.last_focused);
            }
            if let Some(rules) = self.focus_rules_mut(id) { rules.scope = scope; }
        };
        pub fn set_focus_recovery(&mut self, id: NodeId, recovery: FocusRecovery) -> () = {
            if let Some(rules) = self.focus_rules_mut(id) { rules.recovery = recovery.target; }
        };
        pub fn set_nav_neighbors(&mut self, id: NodeId, links: Option<NavNeighbors>) -> () = {
            if let Some(rules) = self.focus_rules_mut(id) { rules.neighbors = links; }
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
    /// Focuses a target within the given surface and begins editing there when allowed.
    #[must_use]
    pub fn set_focus_in(&mut self, root: NodeId, id: NodeId) -> bool {
        self.focus_in(root, Some(id), FocusCause::Programmatic)
    }
    pub(crate) fn focus_in(&mut self, root: NodeId, id: Option<NodeId>, cause: FocusCause) -> bool {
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
                let _ = self.emit_cue(id, CueTrigger::Focus, source, self.center(id));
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
                Interaction::Pointer => None,
                Interaction::Restore => self.keyboard_layer(root, Some(id)),
                _ => self.focus_trap_in(root, self.keyboard_layer(root, Some(id))),
            };
            if intent == Interaction::Pointer && !self.pointer_layer_allows(root, id) { return false; }
            let anchor = intent == Interaction::Activate && self.layers.top_overlay(root)
                .is_some_and(|l| l.kind == LayerKind::Menu && l.anchor == Some(id));
            let (mut reachable, mut scoped) = (false, scope.is_none() || anchor);
            let mut blocked = F::HIDDEN | F::DISABLED;
            blocked.set(F::READ_ONLY, intent == Interaction::Edit);
            !self.availability_flags(root).intersects(blocked) && self.ancestors(id).all(|node| {
                if self.layers.surface(node) == Some(root) {
                    if self.layers.layer(node).is_some_and(|layer| layer.kind == LayerKind::Tooltip) { return false; }
                    reachable = true;
                }
                reachable |= node == root;
                scoped |= scope == Some(node);
                !self.availability_flags(node).intersects(blocked)
                    && (intent != Interaction::Pointer || self.styles[node].pointer_events != crate::PointerEvents::None)
            }) && reachable && scoped
        };
        fn pointer_layer_allows(&self, root: NodeId, id: NodeId) -> bool = {
            let overlay = self.layers.paint_order_in(root).rev().find(|layer| layer.kind != LayerKind::Tooltip
                && (layer.kind.traps_focus() || self.is_within(id, layer.root)));
            overlay.is_none_or(|layer| self.layer_contains_hit(layer, id))
        };
        pub(crate) fn focus_trap(&self, root: NodeId) -> Option<NodeId> = self.focus_trap_in(root, self.keyboard_layer(root, self.focused()));
        fn top_popover(&self, root: NodeId, target: Option<NodeId>) -> Option<NodeId> = self.layers.top_overlay(root)
            .filter(|l| l.kind == LayerKind::Popover && !l.block_shortcuts
                && target.is_some_and(|id| self.is_within(id, l.root))).map(|l| l.root);
        fn keyboard_layer(&self, root: NodeId, target: Option<NodeId>) -> Option<NodeId> = {
            let blocking = self.layers.input_scope(root)?;
            Some(self.top_popover(root, target).unwrap_or(blocking))
        };
        fn focus_trap_in(&self, root: NodeId, layer: Option<NodeId>) -> Option<NodeId> = {
            self.focused().filter(|&id| self.is_within(id, root) || self.layers.surface(self.routed_root(id)) == Some(root))
                .filter(|&id| layer.is_none_or(|scope| self.is_within(id, scope)) || self.top_popover(root, Some(id)).is_some())
                .filter(|&id| self.ancestors(id).all(|node| self.available_style(node).is_some()))
                .and_then(|id| self.scopes(id).find(|(_, scope)| scope.trap)).map(|(id, _)| id).or(layer)
        };
        fn available_style(&self, id: NodeId) -> Option<&NodeStyle> = self.style(id).filter(|_| {
            !self.availability_flags(id).intersects(crate::semantics::SemanticsFlags::HIDDEN | crate::semantics::SemanticsFlags::DISABLED)
        });
        fn is_focusable(&self, id: NodeId, scope: NodeId, surface: NodeId) -> bool = self.style(id).is_some_and(can_focus)
            && self.is_within(id, scope) && self.can_interact_in(surface, id, Interaction::Focus);
        pub(super) fn focused_in(&self, root: NodeId) -> Option<NodeId> = self.focused().filter(|&id| self.is_within(id, root));
        fn navigation(&self, root: NodeId) -> (NodeId, Option<NodeId>, bool) = {
            let trap = self.focus_trap(root);
            let scope = trap.unwrap_or(root);
            (scope, self.focused_in(scope), trap.is_some())
        };
        pub(crate) fn tab_focus(&mut self, root: NodeId, backwards: bool) -> bool = {
            let (scope, current, trap) = self.navigation(root);
            self.navigate_to(root, self.tab_candidate(scope, current, backwards, trap, |id| self.can_interact_in(root, id, Interaction::Focus))) || trap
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
            self.restore_focus(self.interaction_root(old), old, unavailable, |_| false);
        }
    }
    /// Restores focus after a batch of interaction resets, skipping the reset targets.
    pub fn recover_reset_focus(&mut self, old: NodeId, reset: impl Fn(NodeId) -> bool) {
        if self.focused().is_none() {
            self.restore_focus(self.interaction_root(old), old, old, reset);
        }
    }
    pub(super) fn restore_focus(
        &mut self,
        root: NodeId,
        old: NodeId,
        unavailable: NodeId,
        reset: impl Fn(NodeId) -> bool,
    ) {
        let layer = self
            .layers
            .input_scope(root)
            .filter(|&id| !self.is_within(id, unavailable));
        let parent = self.route_parent(unavailable);
        let scope = parent
            .and_then(|id| self.scopes(id).next().map(|(id, _)| id))
            .or(layer)
            .unwrap_or(root);
        let allowed = |id| {
            !reset(id)
                && !self.is_within(id, unavailable)
                && self.is_within(id, scope)
                && self.can_interact_in(root, id, Interaction::Restore)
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
        self.focus_in(root, next, FocusCause::Restored);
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
            for &child in scope.tab_order.iter().filter(|&&child| {
                self.is_within(child, id) && self.available_style(child).is_some_and(can_focus)
            }) {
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
        eligible: impl Fn(NodeId) -> bool,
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
                && eligible(id)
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
            let next = self.tab_candidate(scope, None, false, true, |id| {
                self.can_interact_in(root, id, Interaction::Focus)
            });
            return self.navigate_to(root, next) || trap;
        };
        if self.interactive_viewport(from) {
            return false;
        }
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
            if self.is_focusable(target, scope, root) && self.spatial_bounds(target, from).is_some()
            {
                return self.navigate_to(root, Some(target));
            }
            cursor = target;
        }
        let from_bounds = self.visual_bounds(from).unwrap_or_default();
        let search = |scope| {
            self.nearest_focus(
                |id| id != from && self.is_focusable(id, scope, root),
                |id| SpatialNav::score(from_bounds, self.spatial_bounds(id, from)?, direction),
            )
        };
        let next = self
            .scroll_parent(from, Some(scope))
            .and_then(search)
            .or_else(|| search(scope));
        self.navigate_to(root, next) || trap
    }

    fn spatial_bounds(&self, node: NodeId, from: NodeId) -> Option<Rect> {
        let mut bounds = self.visual_bounds(node)?;
        for parent in self.ancestors(node).skip(1) {
            let style = &self.styles[parent];
            let shared_scroller =
                style.overflow == Overflow::Scroll && self.is_within(from, parent);
            if style.clips_children() && !shared_scroller {
                bounds = bounds.intersection(self.visual_bounds(parent)?)?;
            }
        }
        (bounds.width > 0.0 && bounds.height > 0.0).then_some(bounds)
    }
    fn navigate_to(&mut self, root: NodeId, next: Option<NodeId>) -> bool {
        let Some(next) = next else { return false };
        if !self.focus_in(root, Some(next), FocusCause::Navigated) {
            return false;
        }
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
