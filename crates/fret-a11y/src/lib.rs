//! Projects retained Fret semantics into AccessKit updates and routes semantic actions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use accesskit;
pub use scheduler::{A11yFrame, A11yScrollFrame, A11yValueUpdate};
pub use virtual_viewport::{VirtualItem, VirtualReveal, VirtualViewport};

#[cfg(test)]
mod projection_tests;
mod scheduler;
mod text;
mod virtual_viewport;

use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    iter::successors,
    sync::atomic::{AtomicU64, Ordering},
};

use accesskit::{
    Action, ActionData, ActionRequest, Affine, Node, NodeId as AccessId, Role, ScrollHint, Toggled,
    TreeId, TreeInfo, TreeUpdate,
};
use fret_core::{
    NodeEligibility, NodeId, OccupantId, ScopeKind, SeatId, UiTree,
    behaviors::{Interaction, LayerKind},
    layout::RevealAlignment,
    semantics::{
        A11yAnnouncementCursor, A11yChange, A11yCursor, AriaCurrent, LiveAnnouncement, LiveRegion,
        SemanticActionRequest, SemanticScroll, SemanticsActions as A, SemanticsFlags as F,
        SemanticsNode, SemanticsProjection, SemanticsRole, SortDirection,
    },
    text::{TextContent, TextLayoutCache},
};
use fret_render::Rect;
use scheduler::{A11yThrottleScheduler, ScheduledAnnouncement};
use text::{EditorRevision, PublishedText, without_inline_objects};
use virtual_viewport::{RevealTarget, VirtualWindows, Window};

const INHERITED_FLAGS: F = F::SECRET
    .union(F::DISABLED)
    .union(F::READ_ONLY)
    .union(F::AGENT_HIDDEN);
const INLINE_CHILD_LIMIT: usize = 32;
const ADJUST_VALUE: A = A::SET_VALUE.union(A::INCREMENT).union(A::DECREMENT);
const SYNTHETIC_BIT: u64 = 1 << 63;
// Each AccessKit tree has its own ID namespace. Fret reserves the envelope IDs.
const ROOT: AccessId = AccessId(0);
const GRAFT: AccessId = AccessId(1);
static NEXT_EXPOSURE: AtomicU64 = AtomicU64::new(2);
const ACTIONS: [(Action, A); 19] = [
    (Action::Click, A::ACTIVATE),
    (Action::Focus, A::FOCUS),
    (Action::ReplaceSelectedText, A::EDIT_TEXT),
    (Action::SetTextSelection, A::EDIT_TEXT),
    (Action::SetValue, A::SET_VALUE),
    (Action::Increment, A::INCREMENT),
    (Action::Decrement, A::DECREMENT),
    (Action::Expand, A::EXPAND),
    (Action::Collapse, A::COLLAPSE),
    (Action::ScrollIntoView, A::SCROLL_INTO_VIEW),
    (Action::SetScrollOffset, A::SET_SCROLL_OFFSET),
    (Action::ScrollUp, A::SCROLL_UP),
    (Action::ScrollDown, A::SCROLL_DOWN),
    (Action::ScrollLeft, A::SCROLL_LEFT),
    (Action::ScrollRight, A::SCROLL_RIGHT),
    (Action::ShowContextMenu, A::SHOW_CONTEXT_MENU),
    (Action::Blur, A::BLUR),
    (Action::ShowTooltip, A::SHOW_TOOLTIP),
    (Action::HideTooltip, A::HIDE_TOOLTIP),
];

type Nodes = Vec<(AccessId, Node)>;
type Spatial = (Rect, Affine);

struct ProjectionScope {
    roots: Vec<NodeId>,
    openings: HashMap<NodeId, Option<u64>>,
    modals: HashSet<NodeId>,
    occluded: HashSet<NodeId>,
    submenu_parents: HashMap<NodeId, NodeId>,
    submenus: HashMap<NodeId, Vec<NodeId>>,
}

impl ProjectionScope {
    fn new(tree: &UiTree, surface: NodeId, semantics: &mut SemanticsProjection<'_>) -> Self {
        let mut modals = HashSet::new();
        let mut occluded = HashSet::new();
        let mut layers = Vec::new();
        for layer in tree.layers().paint_order() {
            let Some(owner) = tree.layer_surface(layer.root) else {
                continue;
            };
            let Some(opening) = tree.layer_open_generation(layer.root) else {
                continue;
            };
            let mut presented = false;
            let mut allowed = true;
            for (host, branch) in Self::presentation_route(tree, surface, owner, layer.root) {
                presented |= host == surface;
                allowed = allowed
                    && NodeEligibility::semantics_allow_interaction(semantics.flags(host))
                    && tree.modal_allows(host, branch);
            }
            if !presented {
                continue;
            }
            if layer.kind == LayerKind::Modal {
                let panel = tree.portal_host(layer.root).map(|host| host.panel());
                let kind = if panel.is_some() {
                    ScopeKind::Portal
                } else {
                    ScopeKind::Overlay
                };
                let mount = tree
                    .scope_tree()
                    .scope_for(layer.root, kind)
                    .and_then(|scope| tree.scope_tree().get(scope))
                    .and_then(|scope| scope.mount_scope);
                occluded.extend(
                    [Some(owner), mount, panel]
                        .into_iter()
                        .flatten()
                        .filter(|&branch| !tree.modal_allows(owner, branch)),
                );
                if tree
                    .active_modal_for(owner, layer.root)
                    .is_some_and(|active| active.root == layer.root)
                {
                    modals.insert(layer.root);
                }
            }
            if allowed && NodeEligibility::projects_semantics(semantics.flags(layer.root)) {
                layers.push((layer, opening));
            }
        }

        let mut roots = Vec::new();
        let mut openings = HashMap::new();
        for (id, opening) in std::iter::once((surface, tree.layer_open_generation(surface))).chain(
            layers
                .iter()
                .map(|(layer, opening)| (layer.root, Some(*opening))),
        ) {
            if !occluded.contains(&id)
                && NodeEligibility::projects_semantics(semantics.flags(id))
                && openings.insert(id, opening).is_none()
            {
                roots.push(id);
            }
        }
        let mut submenu_parents = HashMap::new();
        let mut submenus = HashMap::<_, Vec<_>>::new();
        for (layer, _) in layers {
            let Some(parent) = layer
                .parent_layer
                .filter(|parent| openings.contains_key(parent))
            else {
                continue;
            };
            let mut is_menu = |id| {
                semantics
                    .node(id)
                    .is_some_and(|node| node.role == SemanticsRole::Menu)
            };
            if !openings.contains_key(&layer.root) || !is_menu(layer.root) || !is_menu(parent) {
                continue;
            }
            // The anchor can be authored outside the parent menu or hidden during a patch.
            let anchor = layer.anchor.filter(|&anchor| {
                ancestors(tree, anchor)
                    .take_while(|id| !occluded.contains(id))
                    .any(|id| id == parent)
                    && semantics.node(anchor).is_some_and(|node| {
                        matches!(
                            node.role,
                            SemanticsRole::MenuItem
                                | SemanticsRole::MenuItemCheckBox
                                | SemanticsRole::MenuItemRadio
                        ) && NodeEligibility::projects_semantics(node.flags)
                    })
            });
            let owner = anchor.unwrap_or(parent);
            submenu_parents.insert(layer.root, owner);
            submenus.entry(owner).or_default().push(layer.root);
        }
        Self {
            roots,
            openings,
            modals,
            occluded,
            submenu_parents,
            submenus,
        }
    }

    fn presentation_route(
        tree: &UiTree,
        surface: NodeId,
        owner: NodeId,
        target: NodeId,
    ) -> impl Iterator<Item = (NodeId, NodeId)> + '_ {
        successors(Some((owner, target)), move |&(host, _)| {
            if host == surface {
                return None;
            }
            let enclosing_layer = ancestors(tree, host)
                .find(|&id| id == surface || tree.layers().is_layer_root(id))
                .filter(|&id| id != surface)?;
            Some((tree.layer_surface(enclosing_layer)?, host))
        })
    }

    fn membership_boundary(&self, id: NodeId) -> Option<Option<NodeId>> {
        if self.occluded.contains(&id) {
            Some(None)
        } else {
            self.openings.contains_key(&id).then_some(Some(id))
        }
    }

    fn presented_root(&self, tree: &UiTree, id: NodeId) -> Option<NodeId> {
        ancestors(tree, id).find_map(|node| self.membership_boundary(node))?
    }

    fn parent(&self, tree: &UiTree, id: NodeId) -> Option<NodeId> {
        if self.openings.contains_key(&id) {
            self.submenu_parents.get(&id).copied()
        } else {
            tree.parent(id).filter(|_| !tree.layers().is_layer_root(id))
        }
    }
}

struct ProjectionPass<'a> {
    tree: &'a UiTree,
    scope: &'a ProjectionScope,
    windows: &'a VirtualWindows,
    semantics: SemanticsProjection<'a>,
    membership: HashMap<NodeId, Option<NodeId>>,
    path: Vec<NodeId>,
    reserved: HashMap<NodeId, Exposure>,
    scroll_due: bool,
    scroll_containers: &'a [NodeId],
    timed: bool,
    value_focus: Option<NodeId>,
    live: &'a mut Vec<ScheduledAnnouncement>,
}

impl ProjectionPass<'_> {
    fn presented_root(&mut self, id: NodeId) -> Option<NodeId> {
        let mut root = None;
        for node in ancestors(self.tree, id) {
            if let Some(boundary) = self.scope.membership_boundary(node) {
                root = boundary;
                break;
            }
            if let Some(&cached) = self.membership.get(&node) {
                root = cached;
                break;
            }
            if let Some(parent) = self.tree.parent(node)
                && !self.tree.layers().is_layer_root(node)
                && !self.windows.allows_edge(self.tree, parent, node)
            {
                break;
            }
            self.path.push(node);
        }
        for node in self.path.drain(..) {
            self.membership.insert(node, root);
        }
        root
    }

    fn flags(&mut self, id: NodeId) -> Option<F> {
        self.presented_root(id)?;
        let mut flags = self.semantics.flags(id);
        if self.scope.modals.contains(&id) {
            flags.insert(F::MODAL);
        }
        NodeEligibility::projects_semantics(flags).then_some(flags)
    }

    fn node(&mut self, id: NodeId) -> Option<SemanticsNode> {
        let flags = self.flags(id)?;
        let mut semantic = self.semantics.node(id)?;
        semantic.flags = flags;
        Some(semantic)
    }

    fn exposure(
        &mut self,
        published: &HashMap<NodeId, PublishedNode>,
        id: NodeId,
        flags: F,
    ) -> Option<Exposure> {
        let root = self.presented_root(id)?;
        let identity = ExposureIdentity::current(self.tree, id, self.scope.openings[&root], flags)?;
        if identity.text.is_none()
            && !flags.contains(F::SECRET)
            && let Some((_, item)) = self.windows.slot(self.tree, id)
        {
            return Some(Exposure {
                id: item.id,
                identity,
                logical: true,
            });
        }
        if let Some(old) = published
            .get(&id)
            .filter(|node| !node.exposure.logical && node.exposure.identity == identity)
        {
            return Some(old.exposure);
        }
        Some(
            *self
                .reserved
                .entry(id)
                .or_insert_with(|| Exposure::issue(identity)),
        )
    }

    fn table_ancestor(&mut self, parent: NodeId) -> Option<NodeId> {
        for id in ancestors(self.tree, parent) {
            match self.node(id)?.role {
                SemanticsRole::Table | SemanticsRole::Grid => return Some(id),
                SemanticsRole::Row => return None,
                _ if self.scope.openings.contains_key(&id) => return None,
                _ => {}
            }
        }
        None
    }

    fn column_count_from_rows(&mut self, table: NodeId) -> Option<usize> {
        let mut pending: Vec<_> = self
            .windows
            .children(self.tree, table)
            .iter()
            .rev()
            .copied()
            .collect();
        while let Some(id) = pending.pop() {
            if self.scope.openings.contains_key(&id)
                || self.tree.layers().is_layer_root(id)
                || self.flags(id).is_none()
            {
                continue;
            }
            let Some(semantic) = self.semantics.node(id) else {
                continue;
            };
            match semantic.role {
                SemanticsRole::Row => {
                    if semantic.size_of_set.is_some() {
                        return semantic.size_of_set;
                    }
                }
                SemanticsRole::Table | SemanticsRole::Grid => {}
                _ => pending.extend(self.windows.children(self.tree, id).iter().rev().copied()),
            }
        }
        None
    }
}

#[derive(Default)]
struct ProjectionWork {
    pending: Vec<NodeId>,
    full: HashSet<NodeId>,
}

impl ProjectionWork {
    fn rebuild(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        self.pending
            .extend(ids.into_iter().filter(|&id| self.full.insert(id)));
    }
}

/// The result of routing an AccessKit action against the current projection.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum ActionResult {
    /// The request had no eligible target or supported action.
    Ignored,
    /// The bridge applied the request directly to the retained tree.
    Handled,
    /// A native replacement was applied. Notify a controller that owns the edited node.
    TextEdited(NodeId),
    /// Dispatch a validated request to the application's widget controllers.
    Widget(SemanticActionRequest),
    /// Ask the collection owner to reveal a key before settling focus.
    RevealVirtual(VirtualReveal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Exposure {
    id: AccessId,
    identity: ExposureIdentity,
    logical: bool,
}

impl Exposure {
    fn issue(identity: ExposureIdentity) -> Self {
        Self {
            id: next_exposure(),
            identity,
            logical: false,
        }
    }
}

fn next_exposure() -> AccessId {
    let mut id = NEXT_EXPOSURE.load(Ordering::Relaxed);
    loop {
        assert!(id < SYNTHETIC_BIT, "exposure ID space exhausted");
        match NEXT_EXPOSURE.compare_exchange_weak(id, id + 1, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => return AccessId(id),
            Err(current) => id = current,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExposureIdentity {
    occupant: OccupantId,
    semantics_id: u64,
    opening: Option<u64>,
    text: Option<EditorRevision>,
}

impl ExposureIdentity {
    fn current(tree: &UiTree, id: NodeId, opening: Option<u64>, flags: F) -> Option<Self> {
        Some(Self {
            occupant: tree.occupant_id(id)?,
            semantics_id: tree.semantics_id(id),
            opening,
            text: (!flags.contains(F::SECRET))
                .then(|| {
                    tree.text_edit(id)
                        .map(|edit| EditorRevision::current(tree, id, edit))
                })
                .flatten(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VirtualLive {
    item: AccessId,
    node: OccupantId,
    content: u64,
    priority: LiveRegion,
    visible: bool,
}

impl VirtualLive {
    fn stays_visible(self, prior: Self) -> bool {
        self.visible && prior.visible && self.item == prior.item && self.node == prior.node
    }

    fn same_live_source(self, prior: Self) -> bool {
        self.stays_visible(prior) && self.priority == prior.priority
    }
}

#[derive(Debug)]
struct PublishedNode {
    exposure: Exposure,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    flags: F,
    actions: A,
    links: Vec<NodeId>,
    text: Option<PublishedText>,
    shell: Node,
    contents: Option<AccessId>,
    scroll: Option<(AccessId, Node)>,
    virtual_actions: Vec<AccessId>,
    virtual_focus: Option<AccessId>,
    virtual_live: Option<VirtualLive>,
    virtual_row: Option<(AccessId, bool)>,
}

#[derive(Default)]
struct PublishedWindow {
    children: Vec<AccessId>,
    branches: HashSet<NodeId>,
    actions: Vec<AccessId>,
    focus: Option<AccessId>,
}

struct FocusGuard<'a> {
    tree: &'a UiTree,
    scope: &'a ProjectionScope,
    published: &'a HashMap<NodeId, PublishedNode>,
}

impl FocusGuard<'_> {
    fn requested(tree: &UiTree, root: NodeId) -> Option<NodeId> {
        tree.focused_for_seat(SeatId::PRIMARY)
            .filter(|_| tree.focus_surface(SeatId::PRIMARY) == Some(root))
    }

    fn resolve(&self, requested: Option<NodeId>, window_active: bool) -> AccessId {
        let Some(target) = requested.filter(|_| window_active) else {
            return ROOT;
        };
        let mut candidate = None;
        // Only the actual focus target may retain focus while disabled.
        let parent = |id| self.scope.parent(self.tree, id);
        for id in successors(Some(target), |&id| parent(id)) {
            let published = self.published.get(&id).filter(|node| {
                node.parent == parent(id)
                    && (NodeEligibility::semantics_allow_interaction(node.flags)
                        || id == target
                            && node.flags.contains(F::FOCUSABLE)
                            && NodeEligibility::projects_semantics(node.flags))
            });
            if let Some(node) = published {
                candidate.get_or_insert_with(|| node.virtual_focus.unwrap_or(node.exposure.id));
            } else {
                candidate = None;
            }
            if parent(id).is_none() && self.scope.openings.contains_key(&id) {
                return candidate.unwrap_or(ROOT);
            }
        }
        ROOT
    }
}

/// Selects the AccessKit tree and logical-to-device scale of the presented surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraftTarget {
    /// Use [`TreeId::ROOT`] for a window tree or a stable ID for a grafted surface.
    pub tree_id: TreeId,
    /// Device pixels per logical pixel.
    pub scale: f64,
}

/// Retains the topology and text positions already published to one consumer.
#[derive(Debug, Default)]
pub struct Accessibility {
    active: bool,
    cursor: Option<A11yCursor>,
    announcements: Option<A11yAnnouncementCursor>,
    published_announcements: bool,
    source_tree: Option<fret_core::TreeId>,
    scope: Option<(NodeId, TreeId)>,
    roots: Vec<NodeId>,
    occluded: HashSet<NodeId>,
    requested_focus: Option<NodeId>,
    focus: Option<AccessId>,
    window_active: bool,
    scale: f64,
    origin: [f64; 2],
    nodes: HashMap<NodeId, PublishedNode>,
    addressed: HashMap<AccessId, NodeId>,
    link_users: HashMap<NodeId, HashSet<NodeId>>,
    next_synthetic: u64,
    scheduler: A11yThrottleScheduler,
    native_changes: Vec<(NodeId, A11yChange)>,
    native_snapshot_pending: bool,
    virtual_windows: VirtualWindows,
    virtual_targets: HashMap<AccessId, RevealTarget>,
    virtual_live_users: HashMap<AccessId, HashSet<NodeId>>,
}

impl Accessibility {
    fn track_virtual_live(
        &mut self,
        node: NodeId,
        prior: Option<VirtualLive>,
        next: Option<VirtualLive>,
    ) {
        let prior = prior.map(|live| live.item);
        let next = next.map(|live| live.item);
        if prior == next {
            return;
        }
        if let Some(item) = prior
            && let std::collections::hash_map::Entry::Occupied(mut entry) =
                self.virtual_live_users.entry(item)
        {
            entry.get_mut().remove(&node);
            if entry.get().is_empty() {
                entry.remove();
            }
        }
        if let Some(item) = next {
            self.virtual_live_users
                .entry(item)
                .or_default()
                .insert(node);
        }
    }

    /// Whether a consumer has requested this projection.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Stages a collection window before the next projection. The provider is queried at most
    /// 500 times, for the visible band and up to 12 overscan items on either side.
    /// Submit committed keys and slots after reconciliation. Projection follows retained paths
    /// to the selected items and fixed nodes. The owner decides what to mount and where to scroll.
    pub fn set_virtual_viewport(
        &mut self,
        tree: &UiTree,
        viewport: VirtualViewport<'_>,
        item_at: impl FnMut(usize) -> Option<VirtualItem>,
    ) {
        self.virtual_windows.set(tree, viewport, item_at);
    }

    /// Ends logical exposure for this window and restores ordinary retained projection.
    pub fn clear_virtual_viewport(&mut self, container: NodeId) {
        self.virtual_windows.clear(container);
    }

    /// Returns the ID currently published for a retained node in this projection.
    pub fn published_id(&self, node: NodeId) -> Option<AccessId> {
        self.cursor.as_ref()?;
        Some(self.nodes.get(&node)?.exposure.id)
    }

    /// Looks up a published address. [`Self::action`] revalidates the live target before routing.
    pub fn published_node(&self, tree: TreeId, id: AccessId) -> Option<NodeId> {
        self.cursor.as_ref()?;
        self.scope.filter(|&(_, target)| tree == target)?;
        self.addressed.get(&id).copied()
    }

    /// Rebuild on the next publication, including after a logical surface switch.
    pub fn reset(&mut self) {
        *self = Self {
            active: self.active,
            next_synthetic: self.next_synthetic,
            ..Self::default()
        };
    }

    /// Activates projection on a consumer's initial request or deactivates it when disconnected.
    pub fn set_active(&mut self, active: bool) {
        self.reset();
        self.active = active;
    }

    /// Revokes the current graft and publishes an empty native window root when active.
    pub fn clear_window_if_active(
        &mut self,
        mut deliver: impl FnMut(&mut dyn FnMut() -> TreeUpdate),
    ) {
        if !self.active || (self.scope.is_none() && self.focus == Some(ROOT)) {
            return;
        }
        self.reset();
        let mut sent = false;
        deliver(&mut || {
            let first = !std::mem::replace(&mut sent, true);
            let nodes = if first {
                vec![(ROOT, envelope(Role::Window, Vec::new(), 1.0, [0.0; 2]))]
            } else {
                Vec::new()
            };
            update(TreeId::ROOT, first, ROOT, nodes)
        });
        if sent {
            self.focus = Some(ROOT);
        }
    }

    /// Projects changes only when the native adapter calls the supplied update factory.
    /// If the adapter stops accepting a batch, the next publication rebuilds the projection.
    pub fn update_if_active(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        target: GraftTarget,
        deliver: impl FnMut(&mut dyn FnMut() -> TreeUpdate),
    ) {
        self.update_native(tree, root, text, target, None, deliver);
    }

    /// Projects on demand with caller-sampled scroll timing. Call on the final settle even
    /// when nothing else changed. Focus, topology, values, and live announcements keep their
    /// ordinary native publication behavior.
    pub fn update_if_active_with_scroll(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        target: GraftTarget,
        frame: A11yScrollFrame,
        deliver: impl FnMut(&mut dyn FnMut() -> TreeUpdate),
    ) {
        self.update_native(tree, root, text, target, Some(frame), deliver);
    }

    /// Time until the next deferred geometry update, relative to the last scroll tick.
    pub fn next_scroll_update_after(&self) -> Option<std::time::Duration> {
        self.scheduler.next_scroll_update_after()
    }

    fn update_native(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        target: GraftTarget,
        scroll: Option<A11yScrollFrame>,
        mut deliver: impl FnMut(&mut dyn FnMut() -> TreeUpdate),
    ) {
        if !self.active {
            return;
        }
        let scroll_due = self.scheduler.scroll_due(scroll);
        if !scroll_due
            && self.presents(tree, root, target.tree_id)
            && self.native_changes.is_empty()
            && !self.native_snapshot_pending
            && let Some(cursor) = self
                .cursor
                .as_mut()
                .filter(|cursor| cursor.has_pending(tree))
        {
            // Consume geometry into the scheduler without offering an empty update. Keep
            // every other change until the adapter accepts a projection of the current tree.
            match cursor.pull(tree) {
                Ok(changes) => {
                    for (id, change) in changes {
                        if change == A11yChange::Transform
                            && self.defer_scroll_geometry(tree, id, &[])
                        {
                            continue;
                        }
                        self.native_changes.push((id, change));
                    }
                }
                Err(_) => self.native_snapshot_pending = true,
            }
        }
        if !self.needs_update(
            tree,
            root,
            target.tree_id,
            surface_projection(tree, root, target.scale),
        ) && !self.scheduler.has_work(scroll_due, None, false)
        {
            self.scheduler.advance(scroll, false);
            return;
        }
        let mut updates = Vec::new().into_iter();
        let mut sent = None;
        let mut retry_announcements = None;
        deliver(&mut || {
            if let Some((tree_id, focus)) = sent {
                return update(tree_id, false, focus, Vec::new());
            }
            let checkpoint =
                if target.tree_id != TreeId::ROOT && self.presents(tree, root, target.tree_id) {
                    self.announcements.clone()
                } else {
                    None
                };
            updates = self
                .update_projection(tree, root, text, target, None, scroll)
                .into_iter();
            let first = updates.next().unwrap_or_else(|| {
                update(
                    target.tree_id,
                    false,
                    self.focus.unwrap_or(ROOT),
                    Vec::new(),
                )
            });
            if first.tree_id != target.tree_id {
                retry_announcements = checkpoint;
            }
            sent = Some((first.tree_id, first.focus));
            first
        });
        if sent.is_none() {
            self.scheduler.advance(scroll, false);
        }
        for next in updates {
            let (tree_id, focus) = (next.tree_id, next.focus);
            let mut pending = Some(next);
            deliver(&mut || {
                pending
                    .take()
                    .unwrap_or_else(|| update(tree_id, false, focus, Vec::new()))
            });
            if pending.is_some() {
                if let Some(cursor) = retry_announcements {
                    self.announcements = Some(cursor);
                }
                // An interrupted graft must rebuild. Keep the announcement subscription at
                // the last accepted surface update so the retry delivers each message once.
                self.cursor = None;
                break;
            }
            if tree_id == target.tree_id {
                retry_announcements = None;
            }
        }
    }

    fn presents(&self, tree: &UiTree, root: NodeId, tree_id: TreeId) -> bool {
        self.source_tree == Some(tree.id()) && self.scope == Some((root, tree_id))
    }

    fn needs_update(
        &self,
        tree: &UiTree,
        root: NodeId,
        tree_id: TreeId,
        (scale, origin): (f64, [f64; 2]),
    ) -> bool {
        self.active
            && (!self.presents(tree, root, tree_id)
                || self.scale != scale
                || self.origin != origin
                || self.requested_focus != FocusGuard::requested(tree, root)
                || self.window_active != tree.window_has_focus(root)
                || !self.native_changes.is_empty()
                || self.native_snapshot_pending
                || self.virtual_windows.has_dirty()
                || self.published_announcements
                || self
                    .announcements
                    .as_ref()
                    .is_some_and(|cursor| cursor.has_pending(tree))
                || self
                    .cursor
                    .as_ref()
                    .is_none_or(|cursor| cursor.has_pending(tree)))
    }

    /// Builds updates for an active consumer. Submit them in order to the same adapter.
    /// The window graft precedes the first subtree update and its focus notification follows it.
    /// The initial publication subscribes to future live announcements for this surface.
    #[must_use]
    pub fn update(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        target: GraftTarget,
    ) -> Vec<TreeUpdate> {
        self.update_projection(tree, root, text, target, None, None)
    }

    /// Builds a batch with scroll timing for hosts that compose multiple native grafts.
    #[must_use]
    pub fn update_with_scroll(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        target: GraftTarget,
        frame: A11yScrollFrame,
    ) -> Vec<TreeUpdate> {
        self.update_projection(tree, root, text, target, None, Some(frame))
    }

    /// Publishes a committed surface at caller-supplied time. Call on every accessibility tick,
    /// including the final scroll settle, even if the renderer has no work. Deliver the updates
    /// in order just as with [`Self::update`].
    #[must_use]
    pub fn update_with_dt(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        target: GraftTarget,
        frame: A11yFrame<'_>,
    ) -> Vec<TreeUpdate> {
        let scroll = A11yScrollFrame {
            dt: frame.dt,
            scrolling: frame.scrolling,
        };
        self.update_projection(tree, root, text, target, Some(frame), Some(scroll))
    }

    fn update_projection(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        target: GraftTarget,
        frame: Option<A11yFrame<'_>>,
        scroll: Option<A11yScrollFrame>,
    ) -> Vec<TreeUpdate> {
        if !self.active {
            return Vec::new();
        }
        let projection = surface_projection(tree, root, target.scale);
        let dirty = self.needs_update(tree, root, target.tree_id, projection);
        let tree_id = target.tree_id;
        let (scale, origin) = projection;
        let same_surface = self.presents(tree, root, tree_id);
        let initial = !same_surface || self.cursor.is_none();
        if initial {
            let announcements = if same_surface {
                self.announcements.take()
            } else {
                None
            };
            let mut windows = std::mem::take(&mut self.virtual_windows);
            if self.scope.is_some() {
                windows.rotate_exposures();
            }
            self.reset();
            self.virtual_windows = windows;
            self.announcements = announcements;
        }
        let requested_focus = FocusGuard::requested(tree, root);
        let window_active = tree.window_has_focus(root);
        let value_focus = requested_focus.filter(|_| window_active);
        let scroll_due = self.scheduler.advance(scroll, true)
            || self.requested_focus != requested_focus
            || self.window_active != window_active;
        let timed = frame.is_some();
        if !dirty
            && !self.scheduler.has_work(scroll_due, value_focus, timed)
            && frame.is_none_or(|frame| frame.values.is_empty())
        {
            return Vec::new();
        }
        let changes = self
            .cursor
            .get_or_insert_with(|| tree.subscribe_a11y())
            .pull(tree);
        let announcements = self
            .announcements
            .get_or_insert_with(|| tree.subscribe_a11y_announcements(root))
            .pull(tree);
        let flags = tree.semantic_flags(root);
        if self.nodes.get(&root).is_some_and(|old| {
            let identity = old.exposure.identity;
            !identity.occupant.is_live_in(tree) || tree.semantics_id(root) != identity.semantics_id
        }) {
            self.scheduler.clear_live();
        }
        let public_live = NodeEligibility::projects_semantics(flags) && !flags.contains(F::SECRET);
        let mut announcements: Vec<_> = announcements
            .into_iter()
            .map(ScheduledAnnouncement::from)
            .collect();
        let snapshot_pending = std::mem::take(&mut self.native_snapshot_pending);
        let snapshot = initial || changes.is_err() || snapshot_pending;
        let mut native_changes = std::mem::take(&mut self.native_changes);
        let mut changes = native_changes
            .drain(..)
            .chain(changes.into_iter().flatten());
        let mut semantics = tree.semantics_projection();
        let scope = ProjectionScope::new(tree, root, &mut semantics);
        let mut roots_changed = scope.roots != self.roots;
        let mut windows = std::mem::take(&mut self.virtual_windows);
        let mut window_changes = Vec::new();
        if !windows.is_empty() {
            window_changes.extend(changes.by_ref());
            if snapshot
                || roots_changed
                || scope.occluded != self.occluded
                || window_changes
                    .iter()
                    .any(|(_, change)| *change != A11yChange::Transform)
            {
                windows.revoke_stale(tree, &scope);
            }
        }
        if let Some(frame) = frame {
            for &(node, policy) in frame.values {
                let flags = semantics.flags(node);
                if let Some(root) = scope.presented_root(tree, node)
                    && NodeEligibility::projects_semantics(flags)
                    && !flags.contains(F::SECRET)
                    && windows.allows_path(tree, node)
                    && let Some(identity) =
                        ExposureIdentity::current(tree, node, scope.openings[&root], flags)
                {
                    self.scheduler
                        .value_intent(node, identity, policy, frame.dt);
                }
            }
        }
        let pass = ProjectionPass {
            tree,
            scope: &scope,
            windows: &windows,
            semantics,
            membership: HashMap::new(),
            path: Vec::new(),
            reserved: HashMap::new(),
            scroll_due: scroll_due || snapshot,
            scroll_containers: frame.map_or(&[], |frame| frame.scroll_containers),
            timed,
            value_focus,
            live: &mut announcements,
        };
        let mut nodes = self.project(
            pass,
            text,
            changes
                .chain(window_changes)
                .chain(windows.dirty().map(|id| (id, A11yChange::Full))),
            snapshot,
            &mut roots_changed,
        );
        let announcements =
            self.scheduler
                .live_messages(announcements, timed, public_live, |origin| {
                    let node = origin.node.node;
                    origin.node.is_live_in(tree)
                        && self
                            .nodes
                            .get(&node)
                            .and_then(|published| published.virtual_live)
                            .is_some_and(|current| current.same_live_source(origin))
                        && windows
                            .item_containing(tree, node)
                            .is_some_and(|item| !item.overscan && item.id == origin.item)
                });
        let had_announcements = self.published_announcements;
        self.published_announcements = !announcements.is_empty();
        self.native_changes = native_changes;
        windows.clear_dirty();
        self.virtual_windows = windows;

        let mapping_changed = initial || self.scale != scale || self.origin != origin;
        let native = tree_id == TreeId::ROOT;
        let mut updates = Vec::new();
        let mut graft_after = None;
        if !native && (mapping_changed || self.window_active != window_active) {
            let mut parent_nodes = Vec::new();
            if mapping_changed {
                parent_nodes.push((ROOT, envelope(Role::Window, vec![GRAFT], scale, origin)));
            }
            if initial {
                let mut graft = Node::new(Role::GenericContainer);
                graft.set_tree_id(tree_id);
                parent_nodes.push((GRAFT, graft));
            }
            let graft_focus = if initial || !window_active {
                ROOT
            } else {
                GRAFT
            };
            let parent = update(TreeId::ROOT, initial, graft_focus, parent_nodes);
            if graft_focus == ROOT {
                updates.push(parent);
            } else {
                graft_after = Some(parent);
            }
        }
        if snapshot
            || roots_changed
            || native && mapping_changed
            || had_announcements
            || self.published_announcements
        {
            let role = if native {
                Role::Window
            } else {
                Role::GenericContainer
            };
            let mut children: Vec<_> = scope
                .roots
                .iter()
                .copied()
                .filter(|id| !scope.submenu_parents.contains_key(id))
                .filter_map(|id| self.nodes.get(&id).map(|node| node.exposure.id))
                .collect();
            children.extend(announcements.into_iter().map(|announcement| {
                let id = synthetic_id(&mut self.next_synthetic);
                let mut message = Node::new(match announcement.priority {
                    LiveRegion::Polite => Role::Status,
                    LiveRegion::Assertive => Role::Alert,
                });
                message.set_label(without_inline_objects(&announcement.text).as_ref());
                // A transient live region has no layout box. The adapters filter Hidden nodes
                // out of announcement delivery.
                message.set_live(live_priority(announcement.priority));
                message.set_live_atomic();
                nodes.push((id, message));
                id
            }));
            let (scale, origin) = if native {
                (scale, origin)
            } else {
                (1.0, [0.0; 2])
            };
            nodes.push((ROOT, envelope(role, children, scale, origin)));
        }
        let focus = FocusGuard {
            tree,
            scope: &scope,
            published: &self.nodes,
        }
        .resolve(requested_focus, window_active);
        if !nodes.is_empty() || self.focus != Some(focus) {
            updates.push(update(tree_id, initial, focus, nodes));
        }
        // AccessKit resolves focus immediately, so the graft must already have a subtree.
        if !native && initial && window_active {
            graft_after = Some(update(TreeId::ROOT, false, GRAFT, vec![]));
        }
        updates.extend(graft_after);
        self.scope = Some((root, tree_id));
        self.source_tree = Some(tree.id());
        self.requested_focus = requested_focus;
        self.focus = Some(focus);
        self.window_active = window_active;
        self.roots = scope.roots;
        self.occluded = scope.occluded;
        self.scale = scale;
        self.origin = origin;
        updates
    }

    fn defer_scroll_geometry(
        &mut self,
        tree: &UiTree,
        id: NodeId,
        scroll_containers: &[NodeId],
    ) -> bool {
        let defer = self.nodes.get(&id).is_some_and(|old| {
            !text_bounds_changed(tree, id, old)
                && (self.scheduler.has_deferred_transform(id)
                    || ancestors(tree, id).any(|parent| {
                        scroll_containers.contains(&parent)
                            || self.nodes.get(&parent).is_some_and(|old| {
                                old.shell.scroll_x().zip(old.shell.scroll_y()).is_some_and(
                                    |(x, y)| tree.scroll_offset(parent).map(f64::from) != [x, y],
                                )
                            })
                    }))
        });
        if defer {
            self.scheduler.defer_transform(id);
        }
        defer
    }

    fn project(
        &mut self,
        mut pass: ProjectionPass<'_>,
        text: &mut TextLayoutCache,
        changes: impl Iterator<Item = (NodeId, A11yChange)>,
        snapshot: bool,
        roots_changed: &mut bool,
    ) -> Nodes {
        let tree = pass.tree;
        let scope = pass.scope;
        let mut work = ProjectionWork::default();
        work.rebuild(self.scheduler.ready_values(pass.value_focus, pass.timed));
        if !pass.timed {
            self.scheduler.clear_values();
        }
        let mut transforms = Vec::new();
        let ready_scroll: Vec<_> = self.scheduler.take_scroll(pass.scroll_due).collect();
        for (id, change) in changes.chain(
            ready_scroll
                .into_iter()
                .map(|id| (id, A11yChange::Transform)),
        ) {
            if change == A11yChange::Transform {
                if !pass.scroll_due && self.defer_scroll_geometry(tree, id, pass.scroll_containers)
                {
                    continue;
                }
                if let Some(old) = self.nodes.get(&id) {
                    if text_bounds_changed(tree, id, old) {
                        work.rebuild([id]);
                    } else {
                        transforms.push(id);
                    }
                }
            } else {
                work.rebuild([id]);
                if !pass.windows.is_empty() {
                    work.rebuild(ancestors(tree, id).skip(1).filter(|parent| {
                        self.nodes
                            .get(parent)
                            .is_some_and(|node| node.virtual_live.is_some())
                    }));
                }
            }
            if let Some(users) = self.link_users.get(&id)
                && tree.scroll_viewport_rect(id).is_some()
            {
                work.rebuild(users.iter().copied().filter(|user| {
                    self.nodes
                        .get(user)
                        .is_some_and(|old| old.shell.role() == Role::ScrollBar)
                }));
            }
        }
        work.rebuild(
            self.roots
                .iter()
                .copied()
                .filter(|id| !scope.openings.contains_key(id)),
        );
        work.rebuild(self.occluded.symmetric_difference(&scope.occluded).copied());
        for &id in &scope.roots {
            let flags = pass.flags(id);
            let parent = scope.parent(tree, id);
            let published = self.nodes.get(&id);
            if snapshot
                || published.map(|old| old.flags) != flags
                || published.is_some_and(|old| {
                    old.parent != parent || old.exposure.identity.opening != scope.openings[&id]
                })
            {
                work.rebuild([id]);
            } else if parent.is_some() || tree.parent(id).is_some() {
                transforms.push(id);
            }
        }
        let mut output = Vec::new();
        while let Some(id) = work.pending.pop() {
            self.scheduler.published(id);
            let semantic = pass.node(id);
            let exposure = semantic
                .as_ref()
                .and_then(|sem| pass.exposure(&self.nodes, id, sem.flags));
            let old = self.nodes.remove(&id);
            let prior_live = old.as_ref().and_then(|node| node.virtual_live);
            let rotated = old
                .as_ref()
                .is_some_and(|old| Some(old.exposure) != exposure);
            if let Some(old) = &old {
                if rotated && self.addressed.get(&old.exposure.id) == Some(&id) {
                    self.addressed.remove(&old.exposure.id);
                }
                for id in &old.virtual_actions {
                    self.virtual_targets.remove(id);
                }
            }
            let links = semantic
                .as_ref()
                .map_or_else(Vec::new, |sem| link_targets(tree, id, sem));
            self.track_links(
                id,
                old.as_ref().map_or(&[], |old| old.links.as_slice()),
                &links,
            );
            let flags = semantic.as_ref().map_or(F::empty(), |sem| sem.flags);
            let changed = old.as_ref().map_or(F::empty(), |old| old.flags) ^ flags;
            if rotated
                || old.is_some() != semantic.is_some()
                || changed.intersects(F::SECRET | F::DISABLED | F::AGENT_HIDDEN)
            {
                work.rebuild(self.link_users.get(&id).into_iter().flatten().copied());
            }
            let parent = semantic.as_ref().and_then(|_| scope.parent(tree, id));
            let old_parent = old.as_ref().and_then(|old| old.parent);
            if scope.openings.contains_key(&id) && (rotated || old_parent != parent) {
                *roots_changed = true;
            }
            if rotated || old_parent != parent {
                work.rebuild(old_parent.into_iter().chain(parent));
            }
            let children: Vec<_> = if semantic.is_some() {
                pass.windows
                    .children(tree, id)
                    .iter()
                    .copied()
                    .filter(|&child| {
                        tree.parent(child) == Some(id)
                            && !tree.layers().is_layer_root(child)
                            && pass.flags(child).is_some()
                    })
                    .chain(scope.submenus.get(&id).into_iter().flatten().copied())
                    .collect()
            } else {
                Vec::new()
            };
            if !snapshot {
                let old_columns = old
                    .as_ref()
                    .filter(|old| old.shell.role() == Role::Row)
                    .and_then(|old| old.shell.size_of_set());
                let columns = semantic
                    .as_ref()
                    .filter(|sem| sem.role == SemanticsRole::Row)
                    .and_then(|sem| sem.size_of_set);
                let role = semantic.as_ref().map(|sem| role(sem, false));
                let table_boundary = |role| matches!(role, Role::Table | Role::Grid | Role::Row);
                if old_columns != columns
                    || old
                        .as_ref()
                        .is_some_and(|old| table_boundary(old.shell.role()))
                        != role.is_some_and(table_boundary)
                    || old.as_ref().is_some_and(|old| old.children != children)
                    || old.is_some() && old_parent != parent
                {
                    work.rebuild(
                        old_parent.and_then(|parent| self.published_table_ancestor(parent)),
                    );
                    work.rebuild(parent.and_then(|parent| pass.table_ancestor(parent)));
                }
            }
            if let Some(old) = &old
                && !old.children.is_empty()
                && old.children != children
            {
                let projected = (children.len().min(old.children.len()) > INLINE_CHILD_LIMIT)
                    .then(|| children.iter().copied().collect::<HashSet<_>>());
                work.rebuild(old.children.iter().copied().filter(|child| {
                    !projected
                        .as_ref()
                        .map_or_else(|| children.contains(child), |set| set.contains(child))
                }));
            }
            let (Some(mut semantic), Some(exposure)) = (semantic, exposure) else {
                self.track_virtual_live(id, prior_live, None);
                self.scheduler.retire(id);
                continue;
            };
            self.addressed.insert(exposure.id, id);
            pass.reserved.remove(&id);
            let virtual_item = pass.windows.slot(tree, id);
            let virtual_row = virtual_item.map(|(_, item)| (item.id, !item.overscan));
            let prior_row = old.as_ref().and_then(|old| old.virtual_row);
            if prior_row != virtual_row {
                work.rebuild(
                    prior_row
                        .into_iter()
                        .chain(virtual_row)
                        .flat_map(|(item, _)| self.virtual_live_users.get(&item))
                        .flatten()
                        .copied(),
                );
            }
            let inherited_actions =
                A::SHOW_CONTEXT_MENU | A::SCROLL_INTO_VIEW | A::SET_SCROLL_OFFSET;
            let cascade = snapshot
                || changed.intersects(INHERITED_FLAGS)
                || old.as_ref().is_some_and(|old| {
                    (old.actions ^ semantic.actions).intersects(inherited_actions)
                        || old.exposure.identity.opening != exposure.identity.opening
                        || old.exposure.logical != exposure.logical
                        || old.virtual_row != virtual_row
                });
            work.rebuild(
                children
                    .iter()
                    .copied()
                    .filter(|child| cascade || !self.nodes.contains_key(child)),
            );

            let scrollable = tree.node_scrolls(id);
            let mut virtual_live = None;
            if let Some(priority) = semantic.live
                && !semantic.flags.contains(F::SECRET)
                && let Some(item) = pass.windows.item_containing(tree, id)
            {
                // Native adapters announce added live nodes. Virtual rows publish their
                // changes through the queue, based on the same logical key and occupant.
                semantic.live = None;
                semantic.flags.insert(F::LIVE_OFF);
                let message = virtual_status_text(&mut pass, id, &semantic);
                let mut hasher = DefaultHasher::new();
                message.as_str().hash(&mut hasher);
                let current = VirtualLive {
                    item: item.id,
                    node: exposure.identity.occupant,
                    content: hasher.finish(),
                    priority,
                    visible: !item.overscan,
                };
                if !message.trim().is_empty()
                    && prior_live.is_some_and(|prior| {
                        current.stays_visible(prior) && current.content != prior.content
                    })
                {
                    pass.live.push(ScheduledAnnouncement {
                        message: LiveAnnouncement {
                            text: message.into(),
                            priority,
                        },
                        origin: Some(current),
                    });
                }
                virtual_live = Some(current);
            }
            self.track_virtual_live(id, prior_live, virtual_live);
            if virtual_item.is_some() {
                semantic.live = None;
                semantic.flags.insert(F::LIVE_OFF);
            }
            let mut node = project_node(tree, id, &semantic);
            if let Some((window, item)) = virtual_item
                && !semantic.flags.contains(F::SECRET)
            {
                item.place(&mut node, window.total_count);
                if item.overscan && NodeEligibility::semantics_allow_interaction(semantic.flags) {
                    node.add_action(Action::Focus);
                    node.add_action(Action::ScrollIntoView);
                }
            }
            if matches!(node.role(), Role::Table | Role::Grid)
                && node.column_count().is_none()
                && let Some(columns) = pass.column_count_from_rows(id)
            {
                node.set_column_count(columns);
            }
            place(&mut node, spatial(tree, id, parent));
            project_links(&mut pass, &self.nodes, id, &semantic, &mut node);
            if scrollable || node.role() == Role::ScrollView {
                project_scroll(tree, id, &mut node);
            }
            let window = pass.windows.get(id);
            let projected_window = window
                .filter(|_| !semantic.flags.contains(F::SECRET))
                .map_or_else(PublishedWindow::default, |window| {
                    self.project_virtual_window(
                        &mut pass,
                        id,
                        window,
                        semantic.flags,
                        &mut node,
                        &mut output,
                    )
                });
            let mut child_ids: Vec<_> = children
                .iter()
                .filter(|&&child| !projected_window.branches.contains(&child))
                .filter_map(|&child| {
                    let flags = pass.flags(child)?;
                    pass.exposure(&self.nodes, child, flags)
                        .map(|exposure| exposure.id)
                })
                .collect();
            child_ids.extend(projected_window.children);
            let wide = child_ids.len() > INLINE_CHILD_LIMIT;
            let mut previous = old.filter(|_| !rotated);
            let old_scroll = previous
                .as_ref()
                .and_then(|old| old.scroll.as_ref())
                .map(|(id, _)| *id);
            let mut contents = previous.as_ref().and_then(|old| old.contents);
            let published_text = self.project_text(
                tree,
                id,
                text,
                &semantic,
                previous.as_mut().and_then(|old| old.text.take()),
            );
            let text = published_text.map(|(text, runs)| {
                if let Some(selection) = tree.text_edit(id).and_then(|edit| text.selection(edit)) {
                    node.set_text_selection(selection);
                    if NodeEligibility::semantics_allow_interaction(semantic.flags)
                        && (semantic.actions.contains(A::EDIT_TEXT)
                            || semantic.flags.contains(F::READ_ONLY))
                    {
                        node.add_action(Action::SetTextSelection);
                    }
                }
                child_ids.extend(text.ids());
                output.extend(runs);
                text
            });
            let scroll = if !child_ids.is_empty() && (scrollable || old_scroll.is_some() || wide) {
                let contents =
                    *contents.get_or_insert_with(|| synthetic_id(&mut self.next_synthetic));
                let mut children = Node::new(Role::GenericContainer);
                children.set_children(child_ids);
                output.push((contents, children));
                if scrollable || old_scroll.is_some() {
                    let scroll =
                        old_scroll.unwrap_or_else(|| synthetic_id(&mut self.next_synthetic));
                    let mut container = Node::new(Role::GenericContainer);
                    container.set_children([contents]);
                    container.set_transform(content_transform(tree, id));
                    output.push((scroll, container.clone()));
                    node.set_children([scroll]);
                    Some((scroll, container))
                } else {
                    node.set_children([contents]);
                    None
                }
            } else {
                contents = None;
                node.set_children(child_ids);
                None
            };
            let publish_shell =
                if pass.timed && !semantic.flags.contains(F::SECRET) && text.is_none() {
                    self.scheduler.publish_value(
                        id,
                        exposure.identity,
                        &mut node,
                        previous.as_ref().map(|previous| &previous.shell),
                        pass.value_focus == Some(id),
                    )
                } else {
                    self.scheduler.retire(id);
                    true
                };
            if publish_shell {
                output.push((exposure.id, node.clone()));
            }
            self.nodes.insert(
                id,
                PublishedNode {
                    exposure,
                    parent,
                    children,
                    flags,
                    actions: semantic.actions,
                    links,
                    text,
                    shell: node,
                    contents,
                    scroll,
                    virtual_actions: projected_window.actions,
                    virtual_focus: projected_window.focus,
                    virtual_live,
                    virtual_row,
                },
            );
        }
        let mut index = 0;
        let mut seen_transforms = HashSet::new();
        while index < transforms.len() {
            let id = transforms[index];
            index += 1;
            if !seen_transforms.insert(id) {
                continue;
            }
            if work.full.contains(&id) {
                if tree.world_affine(id).is_none()
                    && let Some(node) = self.nodes.get(&id)
                {
                    transforms.extend(node.children.iter().copied());
                }
                continue;
            }
            let Some(old) = self.nodes.get_mut(&id) else {
                continue;
            };
            self.scheduler.published(id);
            let (rect, transform) = spatial(tree, id, old.parent);
            let scrolled =
                old.shell.scroll_x().is_some() && project_scroll(tree, id, &mut old.shell);
            if scrolled
                || old.shell.transform() != Some(&transform)
                || old.shell.bounds() != Some(bounds(rect))
            {
                place(&mut old.shell, (rect, transform));
                output.push((old.exposure.id, old.shell.clone()));
            }
            if let Some((scroll, projection)) = &mut old.scroll {
                let content = content_transform(tree, id);
                if projection.transform() != Some(&content) {
                    projection.set_transform(content);
                    output.push((*scroll, projection.clone()));
                }
            }
            if tree.world_affine(id).is_none() {
                transforms.extend(old.children.iter().copied());
            }
        }
        output
    }

    fn project_virtual_window(
        &mut self,
        pass: &mut ProjectionPass<'_>,
        container: NodeId,
        window: &Window,
        flags: F,
        owner: &mut Node,
        output: &mut Nodes,
    ) -> PublishedWindow {
        window.describe(owner);
        let available = NodeEligibility::semantics_allow_interaction(flags);
        let mut published = PublishedWindow::default();
        for item in window.items().filter(|item| !item.revoked) {
            let (id, reveal, focusable) = if let Some(binding) = item.binding {
                let child = binding.occupant.node;
                let Some(flags) = pass.flags(child) else {
                    continue;
                };
                let Some(exposure) = pass.exposure(&self.nodes, child, flags) else {
                    continue;
                };
                let eligible = !flags.contains(F::SECRET)
                    && NodeEligibility::semantics_allow_interaction(flags);
                if let Some(branch) = window.branch_for(child)
                    && published.branches.insert(branch)
                    && let Some(flags) = pass.flags(branch)
                    && let Some(exposure) = pass.exposure(&self.nodes, branch, flags)
                {
                    published.children.push(exposure.id);
                }
                (exposure.id, item.overscan && eligible, eligible)
            } else {
                output.push((
                    item.id,
                    item.stub(owner.role(), window.total_count, available),
                ));
                published.children.push(item.id);
                (item.id, true, true)
            };
            if reveal && available {
                self.virtual_targets.insert(
                    id,
                    RevealTarget {
                        container,
                        item: item.id,
                        binding: item.binding,
                    },
                );
                published.actions.push(id);
            }
            if item.pinned && available && focusable {
                owner.set_active_descendant(id);
                published.focus = Some(id);
            }
        }
        published
    }

    fn published_table_ancestor(&self, mut id: NodeId) -> Option<NodeId> {
        loop {
            let published = self.nodes.get(&id)?;
            match published.shell.role() {
                Role::Table | Role::Grid => return Some(id),
                Role::Row => return None,
                _ => id = published.parent?,
            }
        }
    }

    fn track_links(&mut self, id: NodeId, old: &[NodeId], new: &[NodeId]) {
        for target in old
            .iter()
            .filter(|target| new.binary_search(target).is_err())
        {
            if let std::collections::hash_map::Entry::Occupied(mut users) =
                self.link_users.entry(*target)
            {
                users.get_mut().remove(&id);
                if users.get().is_empty() {
                    users.remove();
                }
            }
        }
        for &target in new
            .iter()
            .filter(|target| old.binary_search(target).is_err())
        {
            self.link_users.entry(target).or_default().insert(id);
        }
    }

    fn project_text(
        &mut self,
        tree: &UiTree,
        id: NodeId,
        cache: &mut TextLayoutCache,
        semantic: &SemanticsNode,
        old: Option<PublishedText>,
    ) -> Option<(PublishedText, Nodes)> {
        if semantic.flags.contains(F::SECRET) {
            return None;
        }
        let value = match tree.text_content(id)? {
            TextContent::Plain(text) => text,
            TextContent::Rich(rich) => rich.text.as_str(),
        };
        let runs = cache.semantic_runs(tree, id)?;
        let editor = tree
            .text_edit(id)
            .filter(|edit| edit.draft() == value)
            .map(|edit| EditorRevision::current(tree, id, edit));
        Some(PublishedText::build(
            value,
            runs,
            editor,
            old,
            &mut self.next_synthetic,
        ))
    }

    /// Applies a native request or returns a validated action for the caller's controller.
    /// Text replacements report the editor. Editable combo boxes report an `EDIT_TEXT` widget action.
    #[must_use]
    pub fn action(&self, tree: &mut UiTree, request: ActionRequest) -> ActionResult {
        if let Some(target) = self.virtual_targets.get(&request.target_node)
            && matches!(request.action, Action::Focus | Action::ScrollIntoView)
        {
            let alignment = match (request.action, request.data) {
                (_, None) => reveal_alignment(None),
                (Action::ScrollIntoView, Some(ActionData::ScrollHint(hint))) => {
                    reveal_alignment(Some(hint))
                }
                _ => return ActionResult::Ignored,
            };
            let reveal = VirtualReveal {
                container: target.container,
                action: request.action,
                alignment,
                address: request.target_node,
            };
            return if self
                .scope
                .is_some_and(|(_, tree)| tree == request.target_tree)
                && self.virtual_reveal_key(tree, reveal).is_some()
            {
                ActionResult::RevealVirtual(reveal)
            } else {
                ActionResult::Ignored
            };
        }
        self.route_action(tree, request)
            .unwrap_or(ActionResult::Ignored)
    }

    /// Resolves a reveal just before the collection handles it. A stale surface, exposure or
    /// slot binding yields no key. The owner resolves the key against its latest collection.
    pub fn virtual_reveal_key(&self, tree: &UiTree, reveal: VirtualReveal) -> Option<&str> {
        self.cursor.as_ref()?;
        let (root, _) = self.scope?;
        if self.source_tree != Some(tree.id())
            || !matches!(reveal.action, Action::Focus | Action::ScrollIntoView)
        {
            return None;
        }
        let target = *self.virtual_targets.get(&reveal.address)?;
        if target.container != reveal.container {
            return None;
        }
        let owner = self.nodes.get(&target.container)?;
        let scope = ProjectionScope::new(tree, root, &mut tree.semantics_projection());
        self.virtual_windows
            .reveal_key(tree, root, &scope, target, owner.exposure.identity)
    }

    fn route_action(&self, tree: &mut UiTree, request: ActionRequest) -> Option<ActionResult> {
        (self.source_tree == Some(tree.id())).then_some(())?;
        let id = self.published_node(request.target_tree, request.target_node)?;
        let published = self.nodes.get(&id)?;
        let (root, _) = self.scope?;
        let scope = ProjectionScope::new(tree, root, &mut tree.semantics_projection());
        let presented = scope.presented_root(tree, id)?;
        let semantic = tree.semantic_node(id)?;
        if !NodeEligibility::projects_semantics(semantic.flags)
            || !self.virtual_windows.allows_path(tree, id)
            || published.exposure.identity
                != ExposureIdentity::current(tree, id, scope.openings[&presented], semantic.flags)?
        {
            return None;
        }
        if published.exposure.logical {
            let (_, item) = self.virtual_windows.slot(tree, id)?;
            if item.id != request.target_node || semantic.flags.contains(F::SECRET) {
                return None;
            }
        }
        let boundary = ancestors(tree, id)
            .find(|&ancestor| ancestor == root || tree.layers().is_layer_root(ancestor))?;
        let owner = if boundary == root {
            root
        } else {
            tree.layer_surface(boundary)?
        };
        if !ProjectionScope::presentation_route(tree, root, owner, id)
            .all(|(host, branch)| tree.modal_allows(host, branch))
        {
            return None;
        }
        let root = owner;
        let (_, capability) = ACTIONS
            .into_iter()
            .find(|(action, _)| *action == request.action)?;
        if static_separator(&semantic) && capability.intersects(ADJUST_VALUE) {
            return None;
        }
        if semantic.flags.contains(F::SECRET) && capability.intersects(A::EDIT_TEXT | ADJUST_VALUE)
        {
            return None;
        }
        let allowed = if request.action == Action::SetTextSelection {
            NodeEligibility::semantics_allow_interaction(semantic.flags)
                && tree.can_interact_in(root, id, Interaction::Read)
        } else {
            tree.semantic_action_allowed(root, id, capability)
        };
        if !allowed {
            return None;
        }
        if capability.intersects(
            A::EDIT_TEXT | A::SET_VALUE | A::INCREMENT | A::DECREMENT | A::EXPAND | A::COLLAPSE,
        ) && tree.marked_range_utf16(id).is_some()
        {
            return None;
        }
        let widget = |action, numeric| {
            Some(ActionResult::Widget(SemanticActionRequest {
                target: id,
                semantics_id: published.exposure.identity.semantics_id,
                action,
                numeric,
            }))
        };
        let handled = match (request.action, request.data) {
            (Action::Click, None) => return widget(capability, None),
            (Action::Focus, None) => {
                if let Some(previous) = tree.focused()
                    && tree
                        .state_attr(previous, "data-a11y-tab-focus-request")
                        .is_some()
                {
                    let channel = tree.intern_state_attr_channel("accesskit-tab-focus");
                    tree.set_state_attr(previous, channel, "data-a11y-tab-focus-request", None);
                }
                let applied = tree.set_accessibility_focus(root, id);
                if applied
                    && tree.focused() == Some(id)
                    && semantic.role == SemanticsRole::Tab
                    && !semantic.flags.contains(F::SELECTED)
                    && tree.state_attr(id, "data-activation") == Some("automatic")
                {
                    let channel = tree.intern_state_attr_channel("accesskit-tab-focus");
                    tree.set_state_attr(id, channel, "data-a11y-tab-focus-request", Some("true"));
                    tree.mark_dirty(id, fret_core::DirtyFlags::LAYOUT);
                    tree.request_anim_frame(id);
                }
                applied
            }
            (Action::SetTextSelection, Some(ActionData::SetTextSelection(selection))) => {
                let text = published.text.as_ref()?;
                let revision = text.selection_revision()?;
                let anchor = text.utf16(selection.anchor)?;
                let focus = text.utf16(selection.focus)?;
                tree.validate_and_apply_text_selection(id, revision, anchor, focus)
            }
            (
                action @ (Action::ReplaceSelectedText | Action::SetValue),
                Some(ActionData::Value(value)),
            ) => {
                if action == Action::SetValue {
                    let revision = tree.text_edit(id)?.doc_revision();
                    if !tree.set_semantic_text_value(root, id, &value) {
                        return None;
                    }
                    if tree.text_edit(id)?.doc_revision() == revision {
                        return Some(ActionResult::Handled);
                    }
                } else {
                    let range = tree.selected_range_utf16(id)?;
                    let replacement = text::pin_replacement(tree, id, &value);
                    if !value.is_empty() && replacement.is_empty() {
                        return Some(ActionResult::Handled);
                    }
                    if !tree.edit_semantic_text_utf16(root, id, range, &replacement) {
                        return None;
                    }
                }
                if semantic.role == SemanticsRole::ComboBox {
                    return widget(A::EDIT_TEXT, None);
                }
                return Some(ActionResult::TextEdited(id));
            }
            (Action::SetValue, Some(ActionData::NumericValue(value))) => {
                let numeric = semantic.numeric?;
                // Controller-owned spin buttons validate the same domain for numeric and text edits.
                let value = if semantic.role == SemanticsRole::SpinButton
                    && tree.has_control_semantic_action(id, capability)
                {
                    numeric.set_value_input(value)?
                } else {
                    numeric.action_value(capability, Some(value))?
                };
                return widget(capability, Some(value));
            }
            (Action::Increment | Action::Decrement, None) => {
                let value = match semantic.numeric {
                    Some(numeric) => Some(numeric.action_value(capability, None)?),
                    None if semantic.role == SemanticsRole::SpinButton => None,
                    None => return None,
                };
                return widget(capability, value);
            }
            (Action::Expand | Action::Collapse, None) => return widget(capability, None),
            (Action::ShowContextMenu, None) if tree.has_control_semantic_action(id, capability) => {
                return widget(capability, None);
            }
            (Action::SetScrollOffset, Some(ActionData::SetScrollOffset(point))) => {
                let scroll = SemanticScroll::Offset([point.x as f32, point.y as f32]);
                tree.run_semantic_navigation(root, id, capability, Some(scroll))
            }
            (
                Action::ScrollUp | Action::ScrollDown | Action::ScrollLeft | Action::ScrollRight,
                data @ (None | Some(ActionData::ScrollUnit(_))),
            ) => {
                let scroll = matches!(
                    data,
                    Some(ActionData::ScrollUnit(accesskit::ScrollUnit::Item))
                )
                .then_some(SemanticScroll::Item);
                tree.run_semantic_navigation(root, id, capability, scroll)
            }
            (Action::ScrollIntoView, Some(ActionData::ScrollHint(hint))) => {
                tree.run_semantic_reveal(root, id, reveal_alignment(Some(hint)))
            }
            (
                Action::ScrollIntoView
                | Action::ShowContextMenu
                | Action::Blur
                | Action::ShowTooltip
                | Action::HideTooltip,
                None,
            ) => tree.run_semantic_navigation(root, id, capability, None),
            _ => return None,
        };
        handled.then_some(ActionResult::Handled)
    }
}

fn reveal_alignment(hint: Option<ScrollHint>) -> [RevealAlignment; 2] {
    use RevealAlignment::{End, Nearest, Start};

    match hint {
        None => [Nearest, Nearest],
        Some(ScrollHint::TopLeft) => [Start, Start],
        Some(ScrollHint::BottomRight) => [End, End],
        Some(ScrollHint::TopEdge) => [Nearest, Start],
        Some(ScrollHint::BottomEdge) => [Nearest, End],
        Some(ScrollHint::LeftEdge) => [Start, Nearest],
        Some(ScrollHint::RightEdge) => [End, Nearest],
    }
}

fn synthetic_id(next: &mut u64) -> AccessId {
    *next += 1;
    assert!(*next < SYNTHETIC_BIT, "synthetic ID space exhausted");
    AccessId(SYNTHETIC_BIT | *next)
}

fn local_rect(tree: &UiTree, id: NodeId) -> Rect {
    let rect = tree.local_bounds(id).unwrap_or_default();
    Rect::new(0.0, 0.0, rect.width, rect.height)
}

fn surface_spatial(tree: &UiTree, id: NodeId) -> Option<Spatial> {
    let local = local_rect(tree, id);
    if let Some(affine) = tree.world_affine(id) {
        return Some((local, Affine::new(affine.to_cols_array().map(f64::from))));
    }
    let projected = tree.visual_bounds(id)?;
    if local.width > 0.0 && local.height > 0.0 {
        Some((
            local,
            Affine::new([
                f64::from(projected.width) / f64::from(local.width),
                0.0,
                0.0,
                f64::from(projected.height) / f64::from(local.height),
                f64::from(projected.x),
                f64::from(projected.y),
            ]),
        ))
    } else {
        Some((
            Rect::new(0.0, 0.0, projected.width, projected.height),
            Affine::translate((f64::from(projected.x), f64::from(projected.y))),
        ))
    }
}

fn spatial(tree: &UiTree, id: NodeId, parent: Option<NodeId>) -> Spatial {
    // Nested menu layers are visually independent of their accessible parent.
    let reparented_layer = parent.is_some() && tree.layers().is_layer_root(id);
    if !reparented_layer
        && tree.world_affine(id).is_some()
        && parent.is_none_or(|parent| tree.world_affine(parent).is_some())
        && let Some(matrix) = tree.parent_affine(id, parent)
    {
        return (
            local_rect(tree, id),
            Affine::new(matrix.to_cols_array().map(f64::from)),
        );
    }
    let Some((rect, world)) = surface_spatial(tree, id) else {
        return (Rect::default(), Affine::IDENTITY);
    };
    let Some(parent) = parent else {
        return (rect, world);
    };
    let parent_world = surface_spatial(tree, parent).map_or(Affine::IDENTITY, |(_, world)| world);
    let parent_effective = parent_world * content_transform(tree, parent);
    if parent_effective.determinant().abs() <= 1e-12 {
        return (Rect::default(), Affine::IDENTITY);
    }
    (rect, parent_effective.inverse() * world)
}

fn content_transform(tree: &UiTree, id: NodeId) -> Affine {
    let [x, y] = tree.scroll_offset(id).map(f64::from);
    Affine::translate((-x, -y))
}

fn text_bounds_changed(tree: &UiTree, id: NodeId, old: &PublishedNode) -> bool {
    tree.text_content(id).is_some() && old.shell.bounds() != Some(bounds(local_rect(tree, id)))
}

fn project_scroll(tree: &UiTree, id: NodeId, node: &mut Node) -> bool {
    let [x, y] = tree.scroll_offset(id).map(f64::from);
    let [limit_x, limit_y] = tree.scroll_limit(id).map(f64::from);
    let (min_x, max_x) = (limit_x.min(0.0), limit_x.max(0.0));
    let (min_y, max_y) = (limit_y.min(0.0), limit_y.max(0.0));
    let previous = [
        node.scroll_x(),
        node.scroll_x_min(),
        node.scroll_x_max(),
        node.scroll_y(),
        node.scroll_y_min(),
        node.scroll_y_max(),
    ];
    if previous == [x, min_x, max_x, y, min_y, max_y].map(Some) {
        return false;
    }
    node.set_scroll_x(x);
    node.set_scroll_x_min(min_x);
    node.set_scroll_x_max(max_x);
    node.set_scroll_y(y);
    node.set_scroll_y_min(min_y);
    node.set_scroll_y_max(max_y);
    true
}

fn place(node: &mut Node, (rect, transform): Spatial) {
    node.set_bounds(bounds(rect));
    node.set_transform(transform);
}

fn native_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn ancestors(tree: &UiTree, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    successors(Some(id), |&id| {
        tree.parent(id).filter(|_| !tree.layers().is_layer_root(id))
    })
}

fn link_targets(tree: &UiTree, id: NodeId, semantic: &SemanticsNode) -> Vec<NodeId> {
    // Track unresolved links too so an eligible target can be published later.
    let relations = tree.authored_semantics(id).unwrap_or(semantic);
    let mut targets: Vec<_> = [
        semantic.active_descendant,
        tree.semantic_error_message_target(id),
    ]
    .into_iter()
    .flatten()
    .chain(relations.labelled_by_targets())
    .chain(relations.described_by_targets())
    .chain(semantic.labelled_by_targets())
    .chain(semantic.described_by_targets())
    .chain(semantic.controls.iter().copied())
    .chain(semantic.owns.iter().copied())
    .filter(|&target| target != id)
    .collect();
    targets.sort_unstable();
    targets.dedup();
    targets
}

fn project_links(
    pass: &mut ProjectionPass<'_>,
    published: &HashMap<NodeId, PublishedNode>,
    id: NodeId,
    semantic: &SemanticsNode,
    node: &mut Node,
) {
    let mut resolved = |target| {
        if target == id || pass.tree.kind(target).is_none() {
            return None;
        }
        let flags = pass
            .flags(target)
            .filter(|flags| !flags.contains(F::SECRET))?;
        Some((pass.exposure(published, target, flags)?.id, flags))
    };
    let mut relation = |targets: &mut dyn Iterator<Item = NodeId>| {
        let mut ids = Vec::new();
        let mut seen = None;
        for target in targets {
            if let Some((external, _)) = resolved(target) {
                if seen.is_none() && ids.len() >= 5 {
                    seen = Some(ids.iter().copied().collect::<HashSet<_>>());
                }
                if seen
                    .as_mut()
                    .map_or_else(|| !ids.contains(&external), |seen| seen.insert(external))
                {
                    ids.push(external);
                }
            }
        }
        ids
    };
    let labels = relation(&mut semantic.labelled_by_targets());
    if !labels.is_empty() {
        node.set_labelled_by(labels);
    }
    let descriptions = relation(&mut semantic.described_by_targets());
    if !descriptions.is_empty() {
        node.set_described_by(descriptions);
    }
    if let Some((target, _)) = semantic
        .properties
        .as_ref()
        .and_then(|props| props.error_message)
        .and_then(&mut resolved)
    {
        node.set_error_message(target);
    }
    if let Some((target, _)) = semantic
        .active_descendant
        .and_then(&mut resolved)
        .filter(|&(_, flags)| NodeEligibility::semantics_allow_interaction(flags))
    {
        node.set_active_descendant(target);
    }
    for (targets, push) in [
        (
            semantic.controls.as_slice(),
            Node::push_controlled as fn(&mut Node, AccessId),
        ),
        (semantic.owns.as_slice(), Node::push_owned),
    ] {
        let mut seen = HashSet::new();
        for &target in targets {
            if seen.insert(target)
                && let Some((target, _)) = resolved(target)
            {
                push(node, target);
            }
        }
    }
}

fn surface_projection(tree: &UiTree, root: NodeId, scale: f64) -> (f64, [f64; 2]) {
    tree.surface_mapping(root).map_or_else(
        || (native_scale(scale), [0.0; 2]),
        |mapping| {
            (
                f64::from(mapping.scale()),
                mapping.physical_point([0.0; 2]).map(f64::from),
            )
        },
    )
}

fn envelope(role: Role, children: Vec<AccessId>, scale: f64, [x, y]: [f64; 2]) -> Node {
    let mut node = Node::new(role);
    node.set_children(children);
    node.set_transform(Affine::new([scale, 0.0, 0.0, scale, x, y]));
    node
}

fn update(tree_id: TreeId, initial: bool, focus: AccessId, nodes: Nodes) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: initial.then(|| TreeInfo {
            root: ROOT,
            toolkit_name: Some("Fret".into()),
            toolkit_version: Some(env!("CARGO_PKG_VERSION").into()),
        }),
        tree_id,
        focus,
    }
}

fn role(semantic: &SemanticsNode, editable: bool) -> Role {
    use SemanticsRole as R;
    match semantic.role {
        R::Auto | R::Box if semantic.flags.contains(F::MODAL) => Role::Dialog,
        R::Auto | R::Box => Role::GenericContainer,
        R::Text => Role::Label,
        R::TextInput | R::MultilineTextInput if semantic.flags.contains(F::SECRET) => {
            Role::PasswordInput
        }
        R::TextInput => Role::TextInput,
        R::MultilineTextInput => Role::MultilineTextInput,
        R::Button => Role::Button,
        R::Image => Role::Image,
        R::Heading => Role::Heading,
        R::Link => Role::Link,
        R::List => Role::List,
        R::ListItem => Role::ListItem,
        R::Viewport => Role::Pane,
        R::Custom => Role::Group,
        R::ScrollView => Role::ScrollView,
        R::CheckBox => Role::CheckBox,
        R::ListBox => Role::ListBox,
        R::Option => Role::ListBoxOption,
        R::Tree => Role::Tree,
        R::TreeItem => Role::TreeItem,
        R::Tabs => Role::TabList,
        R::Tab => Role::Tab,
        R::TabPanel => Role::TabPanel,
        R::SpinButton => Role::SpinButton,
        R::Dialog => Role::Dialog,
        R::AlertDialog => Role::AlertDialog,
        R::ProgressIndicator => Role::ProgressIndicator,
        R::ComboBox if editable => Role::EditableComboBox,
        R::ComboBox => Role::ComboBox,
        R::Switch => Role::Switch,
        R::Slider => Role::Slider,
        R::RadioButton => Role::RadioButton,
        R::RadioGroup => Role::RadioGroup,
        R::Table => Role::Table,
        R::Grid => Role::Grid,
        R::Row => Role::Row,
        R::Cell => Role::Cell,
        R::GridCell => Role::GridCell,
        R::ColumnHeader => Role::ColumnHeader,
        R::Alert => Role::Alert,
        R::Status => Role::Status,
        R::Menu => Role::Menu,
        R::MenuBar => Role::MenuBar,
        R::MenuItem => Role::MenuItem,
        R::MenuItemCheckBox => Role::MenuItemCheckBox,
        R::MenuItemRadio => Role::MenuItemRadio,
        R::Toolbar => Role::Toolbar,
        R::Tooltip => Role::Tooltip,
        R::Meter => Role::Meter,
        R::Group => Role::Group,
        R::Form => Role::Form,
        R::Navigation => Role::Navigation,
        R::Main => Role::Main,
        R::Region => Role::Region,
        R::Separator => Role::Splitter,
        R::Splitter => Role::Splitter,
        R::ScrollBar => Role::ScrollBar,
        _ => Role::GenericContainer,
    }
}

fn static_separator(semantic: &SemanticsNode) -> bool {
    semantic.role == SemanticsRole::Separator && !semantic.flags.contains(F::FOCUSABLE)
}

fn bounds(rect: Rect) -> accesskit::Rect {
    let [x, y, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
    accesskit::Rect::new(x, y, x + width, y + height)
}

fn virtual_status_text(
    pass: &mut ProjectionPass<'_>,
    id: NodeId,
    semantic: &SemanticsNode,
) -> String {
    let name = |node: &SemanticsNode| {
        node.properties
            .as_ref()
            .and_then(|props| props.valuetext.clone())
            .or_else(|| node.value.clone())
            .or_else(|| node.label.clone())
    };
    if let Some(text) = name(semantic) {
        return without_inline_objects(&text).into_owned();
    }
    let mut text = String::new();
    let mut pending: Vec<_> = pass
        .windows
        .children(pass.tree, id)
        .iter()
        .rev()
        .copied()
        .collect();
    while let Some(child) = pending.pop() {
        let Some(semantic) = pass
            .node(child)
            .filter(|node| !node.flags.contains(F::SECRET))
        else {
            continue;
        };
        if let Some(part) = name(&semantic) {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(without_inline_objects(&part).as_ref());
        } else {
            pending.extend(
                pass.windows
                    .children(pass.tree, child)
                    .iter()
                    .rev()
                    .copied(),
            );
        }
    }
    text
}

fn live_priority(live: LiveRegion) -> accesskit::Live {
    match live {
        LiveRegion::Polite => accesskit::Live::Polite,
        LiveRegion::Assertive => accesskit::Live::Assertive,
    }
}

fn project_node(tree: &UiTree, id: NodeId, semantic: &SemanticsNode) -> Node {
    use fret_core::semantics::{HasPopup, Orientation};

    let flags = semantic.flags;
    let editable = tree
        .text_edit(id)
        .is_some_and(|edit| edit.config().is_some());
    let role = role(semantic, editable);
    let mut node = Node::new(role);
    let label = semantic.label.as_deref();
    if let Some(label) = label.filter(|_| role != Role::Label) {
        node.set_label(without_inline_objects(label).as_ref());
    }
    let fallback = label.filter(|_| role == Role::Label);
    let properties = semantic.properties.as_deref();
    let valuetext = properties
        .and_then(|props| props.valuetext.as_deref())
        .filter(|_| {
            // AccessKit uses the same property for range descriptions and editable text.
            role == Role::SpinButton
                || !editable
                    && !matches!(
                        role,
                        Role::Label
                            | Role::TextInput
                            | Role::MultilineTextInput
                            | Role::PasswordInput
                    )
        });
    if let Some(value) = valuetext.or(semantic.value.as_deref()).or(fallback) {
        node.set_value(without_inline_objects(value).as_ref());
    }
    if let Some(props) = properties {
        if props.required == Some(true) {
            node.set_required();
        }
        if props.busy == Some(true) {
            node.set_busy();
        }
        let sort = match props.sort_direction {
            None | Some(SortDirection::None) => None,
            Some(SortDirection::Ascending) => Some(accesskit::SortDirection::Ascending),
            Some(SortDirection::Descending) => Some(accesskit::SortDirection::Descending),
            Some(SortDirection::Other) => Some(accesskit::SortDirection::Other),
        };
        if let Some(sort) = sort {
            node.set_sort_direction(sort);
        }
        if let Some(shortcuts) = &props.keyshortcuts {
            node.set_keyboard_shortcut(shortcuts.as_str());
        }
        if let Some(description) = &props.role_description {
            node.set_role_description(without_inline_objects(description).as_ref());
        }
        if let Some(current) = props.current {
            node.set_aria_current(match current {
                AriaCurrent::False => accesskit::AriaCurrent::False,
                AriaCurrent::True => accesskit::AriaCurrent::True,
                AriaCurrent::Page => accesskit::AriaCurrent::Page,
                AriaCurrent::Step => accesskit::AriaCurrent::Step,
                AriaCurrent::Location => accesskit::AriaCurrent::Location,
                AriaCurrent::Date => accesskit::AriaCurrent::Date,
                AriaCurrent::Time => accesskit::AriaCurrent::Time,
            });
        }
    }
    if let Some(description) = &semantic.description {
        node.set_description(without_inline_objects(description).as_ref());
    }
    if let Some(test_id) = &semantic.test_id {
        node.set_author_id(test_id.as_str());
    }
    if let Some(placeholder) = &semantic.placeholder {
        node.set_placeholder(without_inline_objects(placeholder).as_ref());
    }
    if let Some(live) = semantic.live {
        node.set_live(live_priority(live));
    } else if semantic.flags.contains(F::LIVE_OFF) {
        node.set_live(accesskit::Live::Off);
    }
    let static_separator = static_separator(semantic);
    if let Some(orientation) = semantic
        .orientation
        .or(static_separator.then_some(Orientation::Horizontal))
    {
        node.set_orientation(match orientation {
            Orientation::Horizontal => accesskit::Orientation::Horizontal,
            Orientation::Vertical => accesskit::Orientation::Vertical,
        });
    }
    if role == Role::EditableComboBox && semantic.has_popup == Some(HasPopup::ListBox) {
        node.set_auto_complete(accesskit::AutoComplete::List);
    }
    if let Some(popup) = semantic.has_popup {
        node.set_has_popup(match popup {
            HasPopup::Menu => accesskit::HasPopup::Menu,
            HasPopup::ListBox => accesskit::HasPopup::Listbox,
            HasPopup::Tree => accesskit::HasPopup::Tree,
            HasPopup::Grid => accesskit::HasPopup::Grid,
            HasPopup::Dialog => accesskit::HasPopup::Dialog,
        });
    }
    if let Some(level) = semantic.level {
        node.set_level(level);
    }
    if let Some(size) = semantic.size_of_set {
        node.set_size_of_set(size);
        if matches!(role, Role::Table | Role::Grid) {
            node.set_row_count(size);
        }
    }
    if matches!(role, Role::Table | Role::Grid)
        && let Some(columns) = semantic
            .properties
            .as_ref()
            .and_then(|props| props.column_count)
    {
        node.set_column_count(columns);
    }
    if let Some(index) = semantic
        .position_in_set
        .and_then(|position| position.checked_sub(1))
    {
        node.set_position_in_set(index);
        match role {
            Role::Row => node.set_row_index(index),
            Role::Cell | Role::GridCell | Role::ColumnHeader => node.set_column_index(index),
            _ => {}
        }
    }
    if flags.contains(F::INVALID) {
        node.set_invalid(accesskit::Invalid::True);
    }
    if semantic.multiselectable {
        node.set_multiselectable();
    }
    if tree.node_clips_children(id) {
        node.set_clips_children();
    }
    for (flag, set) in BOOL_FIELDS {
        if flags.contains(flag) {
            set(&mut node);
        }
    }
    let toggled = match role {
        Role::Button if semantic.pressed.is_some() => semantic.pressed.map(|pressed| {
            if pressed {
                Toggled::True
            } else {
                Toggled::False
            }
        }),
        _ if flags.contains(F::MIXED) => Some(Toggled::Mixed),
        _ if flags.contains(F::CHECKED) => Some(Toggled::True),
        Role::CheckBox
        | Role::RadioButton
        | Role::Switch
        | Role::MenuItemCheckBox
        | Role::MenuItemRadio => Some(Toggled::False),
        _ => None,
    };
    if let Some(toggled) = toggled {
        node.set_toggled(toggled);
    }
    let mut caps = semantic.actions;
    if static_separator {
        caps.remove(ADJUST_VALUE);
    }
    if flags.intersects(F::EXPANDED | F::COLLAPSED) || caps.intersects(A::EXPAND | A::COLLAPSE) {
        node.set_expanded(flags.contains(F::EXPANDED));
    }
    if flags.contains(F::SELECTED)
        || matches!(role, Role::ListBoxOption | Role::TreeItem | Role::Tab)
    {
        node.set_selected(flags.contains(F::SELECTED));
    }
    let numeric = semantic
        .numeric
        .filter(|n| !static_separator && n.is_valid());
    if let Some(n) = numeric {
        node.set_numeric_value(n.value);
        node.set_min_numeric_value(n.min);
        node.set_max_numeric_value(n.max);
        node.set_numeric_value_step(n.step);
    } else if role == Role::ProgressIndicator {
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(100.0);
    }
    for (action, cap) in ACTIONS {
        if !caps.contains(cap) || action == Action::SetTextSelection {
            continue;
        }
        if cap.intersects(A::INCREMENT | A::DECREMENT)
            && !numeric.is_some_and(|n| n.step > 0.0)
            && !(role == Role::SpinButton && semantic.numeric.is_none())
        {
            continue;
        }
        node.add_action(action);
    }
    node
}

type BoolField = (F, fn(&mut Node));
const BOOL_FIELDS: [BoolField; 3] = [
    (F::DISABLED, Node::set_disabled),
    (F::READ_ONLY, Node::set_read_only),
    (F::MODAL, Node::set_modal),
];
