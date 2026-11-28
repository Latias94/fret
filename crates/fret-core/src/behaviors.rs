//! Composable behavior state and paint-only motion for retained trees.

use std::{iter::successors, ops::RangeInclusive};

use fret_render::{Color, Rect};
use rustc_hash::FxHashSet;
use slotmap::{Key, SecondaryMap};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::input::{ChangeSource, CueTrigger, NavDirection};
use crate::layout::{Display, Overflow};
use crate::observe::InvalidationCause;
use crate::{DirtyFlags, NodeId, NodeStyle, PseudoState, TreeError, UiTree, UiValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeepLifecycle {
    #[default]
    Keep,
    Release,
    Destroy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerKind {
    Persistent,
    Popover,
    Menu,
    Modal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layer {
    pub root: NodeId,
    pub kind: LayerKind,
    pub light_dismiss: bool,
    pub block_shortcuts: bool,
}

#[derive(Debug, Default)]
pub struct LayerStack {
    open: Vec<(Layer, Option<NodeId>)>,
    closed: FxHashSet<NodeId>,
}

impl LayerStack {
    pub fn paint_order(&self) -> impl DoubleEndedIterator<Item = Layer> + '_ {
        let layers = || self.open.iter().map(|&(layer, _)| layer);
        layers()
            .filter(|layer| layer.kind != LayerKind::Persistent)
            .chain(layers().filter(|layer| layer.kind == LayerKind::Persistent))
    }

    pub fn contains(&self, root: NodeId) -> bool {
        self.open.iter().any(|(layer, _)| layer.root == root)
    }

    pub(crate) fn is_layer_root(&self, root: NodeId) -> bool {
        self.contains(root) || self.closed.contains(&root)
    }

    pub fn top_overlay(&self) -> Option<Layer> {
        self.open
            .iter()
            .rev()
            .map(|&(layer, _)| layer)
            .find(|layer| layer.kind != LayerKind::Persistent)
    }

    pub(crate) fn blocks_shortcuts(&self) -> bool {
        self.open
            .iter()
            .any(|(layer, _)| layer.kind != LayerKind::Persistent && layer.block_shortcuts)
    }

    fn trap(&self) -> Option<NodeId> {
        let modal = self
            .open
            .iter()
            .rposition(|(layer, _)| layer.kind == LayerKind::Modal)?;
        self.open[modal..]
            .iter()
            .rev()
            .find_map(|(layer, _)| (layer.kind != LayerKind::Persistent).then_some(layer.root))
    }

    fn remove(&mut self, root: NodeId) -> Option<Option<NodeId>> {
        let index = self.open.iter().position(|(layer, _)| layer.root == root)?;
        let (_, return_focus) = self.open.remove(index);
        self.closed.insert(root);
        Some(return_focus)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementSide {
    Above,
    Below,
    Left,
    Right,
}

impl PlacementSide {
    fn flip(self) -> Self {
        match self {
            Self::Above => Self::Below,
            Self::Below => Self::Above,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Positions a popup on its preferred side, flips if that fits better, then shifts into the viewport.
pub fn compute_placement(
    anchor: Rect,
    [width, height]: [f32; 2],
    viewport: Rect,
    side: PlacementSide,
    gap: f32,
) -> (Rect, PlacementSide) {
    let place = |side| {
        let (x, y) = match side {
            PlacementSide::Above => (anchor.x, anchor.y - height - gap),
            PlacementSide::Below => (anchor.x, anchor.y + anchor.height + gap),
            PlacementSide::Left => (anchor.x - width - gap, anchor.y),
            PlacementSide::Right => (anchor.x + anchor.width + gap, anchor.y),
        };
        Rect::new(x, y, width, height)
    };
    let overflow = |r: Rect| match side {
        PlacementSide::Above | PlacementSide::Below => {
            outside(r.y, r.height, viewport.y, viewport.height)
        }
        PlacementSide::Left | PlacementSide::Right => {
            outside(r.x, r.width, viewport.x, viewport.width)
        }
    };
    let mut rect = place(side);
    let opposite = place(side.flip());
    let side = if overflow(opposite) < overflow(rect) {
        rect = opposite;
        side.flip()
    } else {
        side
    };
    rect.x = rect
        .x
        .clamp(viewport.x, viewport.x + (viewport.width - width).max(0.0));
    rect.y = rect
        .y
        .clamp(viewport.y, viewport.y + (viewport.height - height).max(0.0));
    (rect, side)
}

fn outside(start: f32, len: f32, outer: f32, extent: f32) -> f32 {
    (outer - start).max(0.0) + (start + len - outer - extent).max(0.0)
}

pub type RowKey = SmolStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionMode {
    #[default]
    Single,
    Multiple,
}

#[derive(Debug, Default)]
pub struct SelectionModel {
    pub mode: SelectionMode,
    selected: FxHashSet<RowKey>,
    anchor: Option<RowKey>,
}

impl SelectionModel {
    pub fn new(mode: SelectionMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    pub fn contains(&self, key: &str) -> bool {
        self.selected.contains(key)
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    pub fn select(&mut self, key: RowKey, ordered: &[RowKey], extend: bool, toggle: bool) {
        if self.mode == SelectionMode::Multiple {
            let index = |key: &RowKey| ordered.iter().position(|k| k == key);
            if extend
                && let (Some(a), Some(b)) = (self.anchor.as_ref().and_then(index), index(&key))
            {
                if !toggle {
                    self.selected.clear();
                }
                self.selected.extend(
                    ordered[RangeInclusive::new(a.min(b), a.max(b))]
                        .iter()
                        .cloned(),
                );
                return;
            }
            if toggle {
                self.anchor = Some(key.clone());
                if !self.selected.remove(&key) {
                    self.selected.insert(key);
                }
                return;
            }
        }
        self.selected.clear();
        self.anchor = Some(key.clone());
        self.selected.insert(key);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusCause {
    Pointer,
    Navigated,
    #[default]
    Programmatic,
    Restored,
}

#[derive(Debug, Default)]
pub struct FocusScope {
    pub trap: bool,
    pub remember_last: bool,
    pub tab_order: Vec<NodeId>,
    pub last_focused: Option<NodeId>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FocusRecovery {
    pub target: Option<NodeId>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum NavTarget {
    #[default]
    Auto,
    Block,
    Node(NodeId),
    Key(SmolStr),
}

#[derive(Debug, Default)]
pub struct NavNeighbors {
    pub up: NavTarget,
    pub down: NavTarget,
    pub left: NavTarget,
    pub right: NavTarget,
}

impl NavNeighbors {
    fn get(&self, direction: NavDirection) -> &NavTarget {
        match direction {
            NavDirection::Up => &self.up,
            NavDirection::Down => &self.down,
            NavDirection::Left => &self.left,
            NavDirection::Right => &self.right,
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
        match current.and_then(|current| order.iter().position(|&id| id == current)) {
            Some(index) => {
                let next = if backwards {
                    index.checked_sub(1)
                } else {
                    Some(index + 1)
                };
                next.and_then(|i| order.get(i)).copied().or_else(|| {
                    wrap.then(|| {
                        if backwards {
                            order.last()
                        } else {
                            order.first()
                        }
                    })
                    .flatten()
                    .copied()
                })
            }
            None => if backwards {
                order.last()
            } else {
                order.first()
            }
            .copied(),
        }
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
        if p.midpoint(q) <= a.midpoint(b) {
            return None;
        }
        let forward = (p - b).max(0.0);
        let lateral = c.midpoint(d) - r.midpoint(s);
        Some((r >= d || c >= s, forward * forward + lateral * lateral))
    }
}

#[derive(Debug, Default)]
pub(crate) struct FocusState {
    pub id: Option<NodeId>,
    cause: FocusCause,
    candidates: FxHashSet<NodeId>,
    scopes: SecondaryMap<NodeId, FocusScope>,
    recovery: SecondaryMap<NodeId, FocusRecovery>,
    nav_links: SecondaryMap<NodeId, NavNeighbors>,
    history: SmallVec<[NodeId; 8]>,
}

impl UiTree {
    pub fn layers(&self) -> &LayerStack {
        &self.layers
    }

    pub fn open_layer(&mut self, layer: Layer) -> Result<(), TreeError> {
        if self.kind(layer.root).is_none() {
            return Err(TreeError::MissingNode);
        }
        if !self.layers.contains(layer.root) {
            self.clear_pointer_hovers();
            self.layers.closed.remove(&layer.root);
            self.layers.open.push((layer, self.focused()));
            self.layers_changed(layer.root);
            if matches!(layer.kind, LayerKind::Modal | LayerKind::Menu) {
                self.focus_layer(layer.root);
            }
        }
        Ok(())
    }

    pub fn close_layer(&mut self, root: NodeId) -> bool {
        let restore = self.focused().is_some_and(|id| self.is_within(id, root))
            || self.layers.trap() == Some(root);
        let Some(target) = self.layers.remove(root) else {
            return false;
        };
        let transfers: SmallVec<[_; 4]> = self
            .layers
            .open
            .iter()
            .enumerate()
            .filter_map(|(index, (_, return_to))| {
                return_to
                    .filter(|&id| self.is_within(id, root))
                    .map(|_| index)
            })
            .collect();
        for index in transfers {
            self.layers.open[index].1 = target;
        }
        self.suppress_subtree_captures(root);
        self.layers_changed(root);
        if restore {
            let target = target.filter(|&id| self.focus_allowed(id));
            self.focus_with_cause(target, FocusCause::Restored);
            if target.is_none()
                && let Some(scope) = self.layers.trap()
            {
                self.focus_layer(scope);
            }
        }
        true
    }

    fn layers_changed(&mut self, root: NodeId) {
        self.invalidate_paint_order();
        self.invalidate(
            root,
            DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y,
            InvalidationCause::Interaction,
        );
        self.refresh_affines();
        self.clear_pointer_hovers();
        self.reset_key_chord();
    }

    fn focus_layer(&mut self, root: NodeId) {
        let remembered = self
            .focus
            .scopes
            .get(root)
            .and_then(|scope| scope.last_focused);
        let next = remembered
            .filter(|&id| self.is_focusable(id, root))
            .or_else(|| self.tab_candidate(root, None, false, true));
        self.focus_with_cause(next, FocusCause::Restored);
    }

    pub(crate) fn is_within(&self, node: NodeId, root: NodeId) -> bool {
        successors(Some(node), |&id| self.route_parent(id)).any(|id| id == root)
    }

    pub(crate) fn route_parent(&self, node: NodeId) -> Option<NodeId> {
        (!self.layers.is_layer_root(node))
            .then(|| self.parent(node))
            .flatten()
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focus.id
    }

    pub fn focus_cause(&self) -> FocusCause {
        self.focus.cause
    }

    pub fn focus_visible(&self) -> bool {
        self.focused()
            .is_some_and(|id| self.pseudo_state(id).contains(PseudoState::FOCUS_VISIBLE))
    }

    pub fn set_focus(&mut self, id: Option<NodeId>) {
        self.focus_with_cause(id, FocusCause::Programmatic);
    }

    pub fn set_focus_scope(&mut self, id: NodeId, mut scope: FocusScope) {
        if self.kind(id).is_some() {
            if scope.remember_last
                && let Some(focused) = self
                    .focused()
                    .filter(|&focused| self.is_within(focused, id))
            {
                scope.last_focused = Some(focused);
            }
            self.focus.scopes.insert(id, scope);
        }
    }

    pub fn set_focus_recovery(&mut self, id: NodeId, recovery: FocusRecovery) {
        if self.kind(id).is_some() {
            self.focus.recovery.insert(id, recovery);
        }
    }

    pub fn set_nav_neighbors(&mut self, id: NodeId, links: NavNeighbors) {
        if self.kind(id).is_some() {
            self.focus.nav_links.insert(id, links);
        }
    }

    pub(crate) fn update_focus_candidate(&mut self, id: NodeId) {
        if self.style(id).is_some_and(can_focus) {
            self.focus.candidates.insert(id);
        } else {
            self.focus.candidates.remove(&id);
        }
    }

    pub(crate) fn include_focus_candidate(&mut self, id: NodeId) {
        self.focus.candidates.insert(id);
    }

    pub(crate) fn focus_with_cause(&mut self, id: Option<NodeId>, cause: FocusCause) {
        if id.is_some_and(|id| {
            !self.node_available(id) || (cause != FocusCause::Restored && !self.focus_allowed(id))
        }) {
            return;
        }
        let old = self.focus.id;
        self.focus.cause = cause;
        let visible = cause != FocusCause::Pointer && self.active_input_device().focus_visible();
        if old != id {
            self.focus.id = id;
            self.reset_key_chord();
            if let Some(old) = old {
                self.set_pseudo_state(
                    old,
                    PseudoState::FOCUSED | PseudoState::FOCUS_VISIBLE,
                    false,
                );
                self.set_text_editing(old, false);
                self.clear_preedit();
                self.focus.history.retain(|node| *node != old);
                self.focus.history.push(old);
                if self.focus.history.len() > 8 {
                    self.focus.history.remove(0);
                }
            }
            if let Some(id) = id {
                self.set_pseudo_state(id, PseudoState::FOCUSED, true);
                let mut scope = Some(id);
                while let Some(root) = scope {
                    if let Some(scope) = self
                        .focus
                        .scopes
                        .get_mut(root)
                        .filter(|scope| scope.remember_last)
                    {
                        scope.last_focused = Some(id);
                    }
                    scope = self.route_parent(root);
                }
                let source = match cause {
                    FocusCause::Pointer | FocusCause::Navigated => {
                        self.active_input_device().source()
                    }
                    FocusCause::Programmatic | FocusCause::Restored => ChangeSource::Programmatic,
                };
                self.emit_cue(id, CueTrigger::Focus, source, self.center(id));
            }
        }
        if let Some(id) = id {
            self.set_pseudo_state(id, PseudoState::FOCUS_VISIBLE, visible);
        }
    }

    pub(crate) fn node_available(&self, id: NodeId) -> bool {
        self.kind(id).is_some()
            && successors(Some(id), |&id| self.route_parent(id)).all(|id| {
                self.style(id)
                    .is_some_and(|style| style.display != Display::None)
                    && !self.layers.closed.contains(&id)
                    && !self.pseudo_state(id).contains(PseudoState::DISABLED)
            })
    }

    fn focus_allowed(&self, id: NodeId) -> bool {
        let trap = self.layers.trap().or_else(|| {
            self.focused()
                .filter(|&focused| self.node_available(focused))
                .and_then(|id| self.enclosing_scope(id, true))
        });
        self.node_available(id) && trap.is_none_or(|root| self.is_within(id, root))
    }

    fn is_focusable(&self, id: NodeId, root: NodeId) -> bool {
        self.style(id).is_some_and(can_focus) && self.is_within(id, root) && self.node_available(id)
    }

    fn enclosing_scope(&self, id: NodeId, trap_only: bool) -> Option<NodeId> {
        successors(Some(id), |&id| self.route_parent(id)).find(|&id| {
            self.focus
                .scopes
                .get(id)
                .is_some_and(|scope| !trap_only || scope.trap)
                && self.node_available(id)
        })
    }

    pub(crate) fn recover_focus(&mut self, unavailable: NodeId) {
        let Some(old) = self.focused().filter(|&id| self.is_within(id, unavailable)) else {
            return;
        };
        let survives = |root| !self.is_within(root, unavailable);
        let scope = self
            .layers
            .trap()
            .filter(|&root| survives(root))
            .or_else(|| {
                successors(Some(old), |&id| self.route_parent(id))
                    .find(|&id| survives(id) && self.focus.scopes.contains_key(id))
            })
            .or_else(|| successors(Some(old), |&id| self.route_parent(id)).last());
        let allowed = |id| {
            self.node_available(id)
                && scope.is_some_and(|scope| self.is_within(id, scope))
                && survives(id)
        };
        let explicit = self
            .focus
            .recovery
            .get(old)
            .and_then(|rule| rule.target)
            .filter(|&id| allowed(id));
        let [x, y] = self.center(old);
        let nearest = self
            .focus
            .candidates
            .iter()
            .copied()
            .filter(|&id| allowed(id) && self.style(id).is_some_and(can_focus))
            .min_by(|&a, &b| {
                let dist = |id| {
                    let [cx, cy] = self.center(id);
                    (cx - x).powi(2) + (cy - y).powi(2)
                };
                dist(a)
                    .total_cmp(&dist(b))
                    .then_with(|| a.data().as_ffi().cmp(&b.data().as_ffi()))
            });
        let target = explicit.or(nearest).or_else(|| {
            self.focus
                .history
                .iter()
                .rev()
                .copied()
                .find(|&id| allowed(id))
        });
        self.focus_with_cause(target, FocusCause::Restored);
    }

    pub(crate) fn remove_focus_node(&mut self, id: NodeId) {
        self.layers.closed.remove(&id);
        self.focus.candidates.remove(&id);
        self.focus.scopes.remove(id);
        self.focus.recovery.remove(id);
        self.focus.nav_links.remove(id);
        self.focus.history.retain(|old| *old != id);
    }

    pub(crate) fn recover_unavailable_focus(&mut self) {
        if let Some(id) = self.focused().filter(|&id| !self.node_available(id)) {
            self.recover_focus(id);
        }
    }

    fn navigation_scope(&self, root: NodeId) -> NodeId {
        let boundary = self.layers.top_overlay().map_or(root, |layer| layer.root);
        self.focused()
            .and_then(|id| self.enclosing_scope(id, false))
            .filter(|&scope| self.is_within(scope, boundary))
            .unwrap_or(boundary)
    }

    fn tab_candidate(
        &self,
        scope: NodeId,
        current: Option<NodeId>,
        backwards: bool,
        wrap: bool,
    ) -> Option<NodeId> {
        if let Some(preferred) = self
            .focus
            .scopes
            .get(scope)
            .filter(|s| !s.tab_order.is_empty())
        {
            let order: SmallVec<[_; 16]> = preferred
                .tab_order
                .iter()
                .copied()
                .filter(|&id| self.is_focusable(id, scope))
                .collect();
            return RovingFocus::step(&order, current, backwards, wrap);
        }
        let cmp = |a: NodeId, b: NodeId| {
            let index = |id| {
                self.styles[id]
                    .tab_index
                    .filter(|&i| i > 0)
                    .unwrap_or(i32::MAX)
            };
            let order = index(a).cmp(&index(b));
            if a == b || !order.is_eq() {
                return order;
            }
            let path = |id| {
                successors(Some(id), |&id| self.route_parent(id)).collect::<SmallVec<[_; 16]>>()
            };
            let a_path = path(a);
            let b_path = path(b);
            let mut parent = None;
            for (&left, &right) in a_path.iter().rev().zip(b_path.iter().rev()) {
                if left != right {
                    return parent.map_or_else(
                        || left.data().as_ffi().cmp(&right.data().as_ffi()),
                        |id| {
                            self.children(id)
                                .iter()
                                .position(|&child| child == left || child == right)
                                .map_or(std::cmp::Ordering::Equal, |index| {
                                    if self.children(id)[index] == left {
                                        std::cmp::Ordering::Less
                                    } else {
                                        std::cmp::Ordering::Greater
                                    }
                                })
                        },
                    );
                }
                parent = Some(left);
            }
            a_path.len().cmp(&b_path.len())
        };
        let order = |a, b| if backwards { cmp(b, a) } else { cmp(a, b) };
        let candidates = || {
            self.focus
                .candidates
                .iter()
                .copied()
                .filter(|&id| self.is_focusable(id, scope))
        };
        candidates()
            .filter(|&id| current.is_none_or(|old| order(id, old).is_gt()))
            .min_by(|&a, &b| order(a, b))
            .or_else(|| {
                wrap.then(|| candidates().min_by(|&a, &b| order(a, b)))
                    .flatten()
            })
    }

    pub(crate) fn tab_focus(&mut self, root: NodeId, backwards: bool) -> bool {
        let scope = self.navigation_scope(root);
        let wrap = self.layers.trap().is_some()
            || self.focus.scopes.get(scope).is_some_and(|scope| scope.trap);
        let current = self.focused().filter(|&id| self.is_within(id, scope));
        let next = self.tab_candidate(scope, current, backwards, wrap);
        self.navigate_to(next) || wrap
    }

    pub(crate) fn spatial_focus(&mut self, root: NodeId, direction: NavDirection) -> bool {
        let scope = self.navigation_scope(root);
        let Some(from) = self.focused().filter(|&id| self.is_within(id, scope)) else {
            let next = self.tab_candidate(scope, None, false, true);
            return self.navigate_to(next);
        };
        let mut current = from;
        for _ in 0..4 {
            let Some(link) = self
                .focus
                .nav_links
                .get(current)
                .map(|links| links.get(direction))
            else {
                break;
            };
            let to = match link {
                NavTarget::Auto => break,
                NavTarget::Block => return true,
                NavTarget::Node(id) => Some(*id),
                NavTarget::Key(key) => self
                    .focus
                    .candidates
                    .iter()
                    .copied()
                    .filter(|&id| self.key(id) == Some(key.as_str()) && self.is_within(id, scope))
                    .min_by_key(|id| id.data().as_ffi()),
            };
            let Some(to) = to.filter(|&id| id != from && self.is_within(id, scope)) else {
                break;
            };
            if self.is_focusable(to, scope) {
                return self.navigate_to(Some(to));
            }
            current = to;
        }
        let from_bounds = self.visual_bounds(from).unwrap_or_default();
        let search = |root| {
            self.focus
                .candidates
                .iter()
                .copied()
                .filter_map(|id| {
                    if id == from || !self.is_focusable(id, root) {
                        return None;
                    }
                    let (outside, score) =
                        SpatialNav::score(from_bounds, self.visual_bounds(id)?, direction)?;
                    Some((id, outside, score))
                })
                .min_by(|(a, oa, sa), (b, ob, sb)| {
                    oa.cmp(ob)
                        .then_with(|| sa.total_cmp(sb))
                        .then_with(|| a.data().as_ffi().cmp(&b.data().as_ffi()))
                })
                .map(|(id, _, _)| id)
        };
        let local = successors(self.route_parent(from), |&id| self.route_parent(id))
            .take_while(|&id| id != scope)
            .find(|&id| self.styles[id].overflow == Overflow::Scroll);
        let next = local.and_then(search).or_else(|| search(scope));
        self.navigate_to(next) || self.layers.trap().is_some()
    }

    fn navigate_to(&mut self, next: Option<NodeId>) -> bool {
        let Some(next) = next else { return false };
        self.focus_with_cause(Some(next), FocusCause::Navigated);
        let mut cursor = next;
        while let Some(parent) = self.route_parent(cursor) {
            cursor = parent;
            if self.styles[parent].overflow != Overflow::Scroll {
                continue;
            }
            let (Some(parent_inverse), Some(item_world)) = (
                self.node_inverse(parent),
                self.node_inverse(next)
                    .and_then(|inverse| inverse.inverse()),
            ) else {
                continue;
            };
            let view = self.bounds[parent];
            let item = parent_inverse.compose(item_world).bounds(self.bounds[next]);
            let axis = |start: f32, len: f32, inner: f32, extent: f32| {
                if inner < start {
                    inner - start
                } else {
                    (inner + extent - start - len).max(0.0)
                }
            };
            self.scroll_by(
                parent,
                [
                    axis(view.x, view.width, item.x, item.width),
                    axis(view.y, view.height, item.y, item.height),
                ],
                true,
            );
        }
        true
    }
}

pub(crate) fn can_focus(style: &NodeStyle) -> bool {
    style.tab_index.map_or(style.focusable, |index| index >= 0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curve {
    Linear,
    CubicBezier(f32, f32, f32, f32),
    Spring { response: f32, damping: f32 },
    Steps(u16, bool),
}

impl Curve {
    pub fn sample(self, progress: f32) -> f32 {
        let p = progress.clamp(0.0, 1.0);
        if p == 1.0 {
            return 1.0;
        }
        match self {
            Self::Linear => p,
            Self::CubicBezier(x1, y1, x2, y2) => {
                let bezier = |t: f32, a, b| {
                    let u = 1.0 - t;
                    3.0 * u * t * (u * a + t * b) + t * t * t
                };
                if p == 0.0 {
                    return 0.0;
                }
                let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
                for _ in 0..16 {
                    let t = lo.midpoint(hi);
                    if bezier(t, x1.clamp(0.0, 1.0), x2.clamp(0.0, 1.0)) < p {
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
        }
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
        if z < 1.0 {
            let w = (1.0 - z * z).sqrt();
            let (sin, cos) = (w * t).sin_cos();
            return 1.0 - (-z * t).exp() * (cos + z * sin / w);
        }
        let w = (z * z - 1.0).sqrt();
        let slow = 1.0 / (z + w);
        let fast = z + w;
        1.0 - (fast * (-slow * t).exp() - slow * (-fast * t).exp()) / (2.0 * w)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionProperty {
    Background,
    BorderColor,
    TextColor,
    Tint,
    Opacity,
    TranslateX,
    TranslateY,
    ScaleX,
    ScaleY,
    Rotation,
}

impl MotionProperty {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "background" | "bg" => Self::Background,
            "border-color" => Self::BorderColor,
            "color" | "text-color" => Self::TextColor,
            "tint" => Self::Tint,
            "opacity" => Self::Opacity,
            "translate-x" => Self::TranslateX,
            "translate-y" => Self::TranslateY,
            "scale-x" => Self::ScaleX,
            "scale-y" => Self::ScaleY,
            "rotation" => Self::Rotation,
            _ => return None,
        })
    }

    pub(crate) fn spatial(self) -> bool {
        matches!(
            self,
            Self::TranslateX | Self::TranslateY | Self::ScaleX | Self::ScaleY | Self::Rotation
        )
    }

    fn channel(self, style: &NodeStyle) -> Option<MotionValue> {
        Some(match self {
            Self::Background => style.background.into(),
            Self::BorderColor => style.border_color.into(),
            Self::TextColor => style.text_color.into(),
            Self::Tint => style.tint.into(),
            Self::Opacity => MotionValue::Number(style.opacity),
            _ => return None,
        })
    }

    fn write_style(self, style: &mut NodeStyle, value: MotionValue) {
        match (self, value) {
            (Self::Background, MotionValue::Color(v)) => style.background = v,
            (Self::BorderColor, MotionValue::Color(v)) => style.border_color = v,
            (Self::TextColor, MotionValue::Color(v)) => style.text_color = v,
            (Self::Tint, MotionValue::Color(v)) => style.tint = v,
            (Self::Opacity, MotionValue::Number(v)) => style.opacity = v.clamp(0.0, 1.0),
            _ => {}
        }
    }

    fn transform_channel(self, transform: &mut crate::Transform2d) -> Option<&mut f32> {
        Some(match self {
            Self::TranslateX => &mut transform.translate[0],
            Self::TranslateY => &mut transform.translate[1],
            Self::ScaleX => &mut transform.scale[0],
            Self::ScaleY => &mut transform.scale[1],
            Self::Rotation => &mut transform.rotation,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum MotionValue {
    Color(Color),
    Number(f32),
}

impl From<Color> for MotionValue {
    fn from(color: Color) -> Self {
        Self::Color(color)
    }
}

impl MotionValue {
    fn read(value: &UiValue) -> Option<Self> {
        match value {
            UiValue::Color(color) => Some((*color).into()),
            _ => value.pixel_scalar().map(Self::Number),
        }
    }

    fn mix(self, end: Self, t: f32) -> Self {
        let lerp = |a: f32, b: f32| a + (b - a) * t;
        match (self, end) {
            (Self::Number(a), Self::Number(b)) => Self::Number(lerp(a, b)),
            (Self::Color(a), Self::Color(b)) => Color::from_linear(
                lerp(a.r, b.r),
                lerp(a.g, b.g),
                lerp(a.b, b.b),
                lerp(a.a, b.a).clamp(0.0, 1.0),
            )
            .into(),
            _ => end,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionSpec {
    /// Duration in seconds.
    pub duration: f32,
    pub curve: Curve,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeyframeTrack {
    pub property: MotionProperty,
    /// Ordered offsets in `0..=1`, with paint-only values.
    pub frames: Vec<(f32, UiValue)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    pub duration: f32,
    pub curve: Curve,
    pub looping: bool,
    pub essential: bool,
    pub tracks: Vec<KeyframeTrack>,
}

#[derive(Debug)]
pub struct TransitionTrack {
    property: MotionProperty,
    from: MotionValue,
    to: MotionValue,
    spec: TransitionSpec,
    elapsed: f32,
}

impl TransitionTrack {
    fn duration(&self, reduced: bool) -> f32 {
        if !reduced {
            return self.spec.duration;
        }
        if self.property.spatial() {
            0.0
        } else {
            self.spec.duration.min(0.1)
        }
    }
}

#[derive(Debug)]
struct AnimationPlayer {
    animation: Animation,
    elapsed: f32,
    sampled: Option<f32>,
}

#[derive(Debug, Default)]
pub(crate) struct MotionState {
    reduced: bool,
    specs: SecondaryMap<NodeId, SmallVec<[(MotionProperty, TransitionSpec); 2]>>,
    active: SecondaryMap<NodeId, SmallVec<[TransitionTrack; 2]>>,
    timelines: SecondaryMap<NodeId, AnimationPlayer>,
}

impl MotionState {
    fn change(
        &mut self,
        id: NodeId,
        prop: MotionProperty,
        from: MotionValue,
        to: MotionValue,
    ) -> bool {
        let Some(&(_, spec)) = self
            .specs
            .get(id)
            .and_then(|specs| specs.iter().find(|(p, _)| *p == prop))
        else {
            return false;
        };
        let tracks = self.active.entry(id).expect("live node").or_default();
        if let Some(index) = tracks.iter().position(|t| t.property == prop) {
            if tracks[index].to == to {
                return true;
            }
            tracks.swap_remove(index);
        }
        let track = TransitionTrack {
            property: prop,
            from,
            to,
            spec,
            elapsed: 0.0,
        };
        if from == to || track.duration(self.reduced) <= 0.0 {
            return false;
        }
        tracks.push(track);
        true
    }

    pub(crate) fn retarget_style(&mut self, id: NodeId, old: &NodeStyle, new: &mut NodeStyle) {
        let count = self.specs.get(id).map_or(0, SmallVec::len);
        for index in 0..count {
            let prop = self.specs[id][index].0;
            if let (Some(from), Some(to)) = (prop.channel(old), prop.channel(new))
                && self.change(id, prop, from, to)
            {
                prop.write_style(new, from);
            }
        }
    }

    pub(crate) fn retarget_transform(
        &mut self,
        id: NodeId,
        mut old: crate::Transform2d,
        new: &mut crate::Transform2d,
    ) {
        let count = self.specs.get(id).map_or(0, SmallVec::len);
        for index in 0..count {
            let prop = self.specs[id][index].0;
            if let (Some(from), Some(to)) = (
                prop.transform_channel(&mut old),
                prop.transform_channel(new),
            ) && self.change(
                id,
                prop,
                MotionValue::Number(*from),
                MotionValue::Number(*to),
            ) {
                *to = *from;
            }
        }
    }

    pub(crate) fn remove(&mut self, id: NodeId) {
        self.specs.remove(id);
        self.active.remove(id);
        self.timelines.remove(id);
    }
}

impl UiTree {
    pub fn reduced_motion(&self) -> bool {
        self.motion.reduced
    }

    pub fn set_reduced_motion(&mut self, reduced: bool) {
        if self.motion.reduced != reduced {
            self.motion.reduced = reduced;
            self.tick_animations(0.0);
        }
    }

    pub fn set_transitions(&mut self, id: NodeId, specs: &[(MotionProperty, TransitionSpec)]) {
        if self.kind(id).is_none() {
            return;
        }
        let specs: SmallVec<[_; 2]> = specs
            .iter()
            .copied()
            .filter(|(_, spec)| spec.duration.is_finite() && spec.duration > 0.0)
            .collect();
        if let Some(mut tracks) = self.motion.active.remove(id) {
            tracks.retain(|track| {
                if specs
                    .iter()
                    .any(|(property, _)| *property == track.property)
                {
                    return true;
                }
                self.write_motion(id, track.property, track.to);
                false
            });
            if !tracks.is_empty() {
                self.motion.active.insert(id, tracks);
            }
        }
        if specs.is_empty() {
            self.motion.specs.remove(id);
        } else {
            self.motion.specs.insert(id, specs);
        }
    }

    pub fn set_animation(&mut self, id: NodeId, animation: Option<Animation>) {
        if self.kind(id).is_none() {
            return;
        }
        if let Some(animation) = animation.filter(|a| a.duration.is_finite() && a.duration > 0.0) {
            if self
                .motion
                .timelines
                .get(id)
                .is_none_or(|p| p.animation != animation)
            {
                self.motion.timelines.insert(
                    id,
                    AnimationPlayer {
                        animation,
                        elapsed: 0.0,
                        sampled: None,
                    },
                );
            }
        } else {
            self.motion.timelines.remove(id);
        }
    }

    /// Advances active tracks. Returns true when paint changed or motion is still running.
    pub fn tick_animations(&mut self, delta_seconds: f32) -> bool {
        let dt = if delta_seconds.is_finite() {
            delta_seconds.max(0.0)
        } else {
            0.0
        };
        let reduced = self.motion.reduced;
        let mut active = std::mem::take(&mut self.motion.active);
        let mut changed = false;
        active.retain(|id, tracks| {
            tracks.retain_mut(|track| {
                let duration = track.duration(reduced);
                track.elapsed += dt;
                let done = track.elapsed >= duration;
                let value = if done {
                    track.to
                } else {
                    track
                        .from
                        .mix(track.to, track.spec.curve.sample(track.elapsed / duration))
                };
                changed |= self.write_motion(id, track.property, value);
                !done
            });
            !tracks.is_empty()
        });
        let mut running = !active.is_empty();
        self.motion.active = active;
        let mut timelines = std::mem::take(&mut self.motion.timelines);
        for (id, player) in &mut timelines {
            let animation = &player.animation;
            let hold = animation.looping && reduced && !animation.essential;
            if !hold {
                player.elapsed = if animation.looping {
                    (player.elapsed + dt).rem_euclid(animation.duration)
                } else {
                    (player.elapsed + dt).min(animation.duration)
                };
            }
            running |= !hold && (animation.looping || player.elapsed < animation.duration);
            let at = if hold {
                0.0
            } else {
                player.elapsed / animation.duration
            };
            if player.sampled == Some(at) {
                continue;
            }
            player.sampled = Some(at);
            for track in &animation.tracks {
                if let Some(value) = sample_keyframes(&track.frames, at, animation.curve) {
                    changed |= self.write_motion(id, track.property, value);
                }
            }
        }
        self.motion.timelines = timelines;
        changed || running
    }

    fn write_motion(&mut self, id: NodeId, property: MotionProperty, value: MotionValue) -> bool {
        if property.spatial() {
            let mut transform = self.transform(id).unwrap_or_default();
            if let (Some(channel), MotionValue::Number(value)) =
                (property.transform_channel(&mut transform), value)
                && *channel != value
            {
                *channel = value;
                return self.write_transform(id, transform);
            }
        } else if let Some(style) = self.styles.get_mut(id) {
            let old = property.channel(style);
            property.write_style(style, value);
            if property.channel(style) != old {
                self.mark_dirty(id, DirtyFlags::PAINT);
                return true;
            }
        }
        false
    }

    pub(crate) fn animate_property(
        &mut self,
        id: NodeId,
        property: MotionProperty,
        value: &UiValue,
    ) -> bool {
        let (Some(from), Some(to)) = (property.channel(&self.styles[id]), MotionValue::read(value))
        else {
            return false;
        };
        std::mem::discriminant(&from) == std::mem::discriminant(&to)
            && self.motion.change(id, property, from, to)
    }

    pub(crate) fn apply_spatial_property(
        &mut self,
        id: NodeId,
        prop: MotionProperty,
        value: &UiValue,
    ) -> bool {
        let mut transform = self.transform(id).unwrap_or_default();
        let Some(channel) = prop.transform_channel(&mut transform) else {
            return false;
        };
        let default = if matches!(prop, MotionProperty::ScaleX | MotionProperty::ScaleY) {
            1.0
        } else {
            0.0
        };
        let Some(value) = value
            .pixel_scalar()
            .or_else(|| matches!(value, UiValue::Null).then_some(default))
        else {
            return false;
        };
        if self.motion.change(
            id,
            prop,
            MotionValue::Number(*channel),
            MotionValue::Number(value),
        ) {
            return true;
        }
        *channel = value;
        self.write_transform(id, transform)
    }
}

fn sample_keyframes(frames: &[(f32, UiValue)], at: f32, curve: Curve) -> Option<MotionValue> {
    let index = frames.partition_point(|(t, _)| *t <= at);
    let (a, start) = frames.get(index.saturating_sub(1))?;
    let start = MotionValue::read(start)?;
    if let Some((b, end)) = frames.get(index)
        && b > a
        && at > *a
    {
        Some(start.mix(MotionValue::read(end)?, curve.sample((at - a) / (b - a))))
    } else {
        Some(start)
    }
}
