//! Projects retained Fret semantics into AccessKit updates and routes semantic actions.

pub use accesskit;

use std::{
    collections::{HashMap, HashSet},
    iter::successors,
    ops::Range,
};

use accesskit::{
    Action, ActionData, ActionRequest, Affine, Node, NodeId as AccessId, Role, TextPosition,
    TextSelection, Toggled, TreeId, TreeInfo, TreeUpdate,
};
use fret_core::{
    NodeId, UiTree,
    behaviors::Interaction,
    semantics::{
        A11yChange, SemanticActionRequest, SemanticsActions as A, SemanticsFlags as F,
        SemanticsNode, SemanticsNumeric, SemanticsRole,
    },
    text::{TextContent, TextLayoutCache, semantic_text_runs},
};
use fret_render::Rect;

const EXCLUDED: F = F::HIDDEN.union(F::DEBUG_OVERLAY);
const TEXT_BIT: u64 = 1 << 63;
// Live slotmap IDs have a nonzero generation. Each AccessKit tree has its own ID namespace.
const ROOT: AccessId = AccessId(0);
const GRAFT: AccessId = AccessId(1);
const ACTIONS: [(Action, A); 9] = [
    (Action::Click, A::ACTIVATE),
    (Action::Focus, A::FOCUS),
    (Action::ReplaceSelectedText, A::EDIT_TEXT),
    (Action::SetTextSelection, A::EDIT_TEXT),
    (Action::SetValue, A::SET_VALUE),
    (Action::Increment, A::INCREMENT),
    (Action::Decrement, A::DECREMENT),
    (Action::Expand, A::EXPAND),
    (Action::Collapse, A::COLLAPSE),
];

type Nodes = Vec<(AccessId, Node)>;
type Spatial = (Rect, Affine);

#[derive(Default)]
struct ProjectionWork {
    pending: Vec<(NodeId, A11yChange)>,
    full: HashSet<NodeId>,
}

impl ProjectionWork {
    fn rebuild(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        self.pending.extend(
            ids.into_iter()
                .filter(|&id| self.full.insert(id))
                .map(|id| (id, A11yChange::Full)),
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum ActionResult {
    Ignored,
    Handled,
    /// Dispatch a validated request to the application's widget controllers.
    Widget(SemanticActionRequest),
}
#[derive(Debug)]
struct PublishedNode {
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    origin: [f32; 2],
    flags: F,
    label: Option<NodeId>,
    text: Option<PublishedText>,
    shell: Node,
    scroll: Option<(AccessId, Node)>,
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
    source_tree: Option<fret_core::TreeId>,
    scope: Option<(NodeId, TreeId)>,
    roots: Vec<NodeId>,
    focus: Option<AccessId>,
    scale: f64,
    nodes: HashMap<NodeId, PublishedNode>,
    label_users: HashMap<NodeId, HashSet<NodeId>>,
    next_run: u64,
}

impl Accessibility {
    /// Rebuild on the next publication, including after a logical surface switch.
    pub fn reset(&mut self) {
        *self = Self {
            active: self.active,
            next_run: self.next_run,
            ..Self::default()
        };
    }

    /// Activates projection on a consumer's initial request or deactivates it when disconnected.
    pub fn set_active(&mut self, active: bool) {
        self.reset();
        self.active = active;
    }

    /// Projects changes only when the native adapter calls the supplied update factory.
    /// If the adapter stops accepting a batch, the next publication rebuilds the projection.
    pub fn update_if_active(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        target: GraftTarget,
        mut deliver: impl FnMut(&mut dyn FnMut() -> TreeUpdate),
    ) {
        if !self.needs_update(tree, root, target) {
            return;
        }
        let mut updates = Vec::new().into_iter();
        let mut sent = None;
        deliver(&mut || {
            if let Some((tree_id, focus)) = sent {
                return update(tree_id, false, focus, Vec::new());
            }
            updates = self.update(tree, root, text, target).into_iter();
            let first = updates
                .next()
                .unwrap_or_else(|| update(target.tree_id, false, self.focus(tree), Vec::new()));
            sent = Some((first.tree_id, first.focus));
            first
        });
        for next in updates {
            let (tree_id, focus) = (next.tree_id, next.focus);
            let mut pending = Some(next);
            deliver(&mut || {
                pending
                    .take()
                    .unwrap_or_else(|| update(tree_id, false, focus, Vec::new()))
            });
            if pending.is_some() {
                self.reset();
                break;
            }
        }
    }

    fn needs_update(&self, tree: &UiTree, root: NodeId, target: GraftTarget) -> bool {
        self.active
            && (self.source_tree != Some(tree.id())
                || self.scope != Some((root, target.tree_id))
                || self.scale != native_scale(target.scale)
                || self.focus != Some(self.focus(tree))
                || tree.has_a11y_dirty()
                || self.roots.iter().any(|&root| tree.kind(root).is_none()))
    }

    /// Builds updates for an active consumer. Submit them in order to the same adapter.
    /// The window graft precedes the first subtree update and its focus notification follows it.
    #[must_use]
    pub fn update(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        target: GraftTarget,
    ) -> Vec<TreeUpdate> {
        if !self.needs_update(tree, root, target) {
            return Vec::new();
        }
        let GraftTarget { tree_id, scale } = target;
        let scale = native_scale(scale);
        let initial = self.source_tree != Some(tree.id()) || self.scope != Some((root, tree_id));
        if initial {
            self.reset();
        }
        let layers = tree.layers().paint_order_in(root).map(|layer| layer.root);
        let roots: Vec<_> = std::iter::once(root)
            .chain(layers.filter(|&id| id != root))
            .filter(|&id| !tree.semantic_flags(id).intersects(EXCLUDED))
            .collect();
        let roots_changed = roots != self.roots;
        let mut nodes = self.project(tree, &roots, text, initial);
        tree.clear_a11y_dirty();

        let focus = self.focus(tree);
        let scale_changed = initial || self.scale != scale;
        let native = tree_id == TreeId::ROOT;
        let mut updates = Vec::new();
        if !native && scale_changed {
            let mut nodes = vec![(ROOT, envelope(Role::Window, vec![GRAFT], scale))];
            if initial {
                let mut graft = Node::new(Role::GenericContainer);
                graft.set_tree_id(tree_id);
                nodes.push((GRAFT, graft));
            }
            updates.push(update(
                TreeId::ROOT,
                initial,
                if initial { ROOT } else { GRAFT },
                nodes,
            ));
        }
        if initial || roots_changed || native && scale_changed {
            let role = if native {
                Role::Window
            } else {
                Role::GenericContainer
            };
            let children = roots.iter().copied().map(access_id).collect();
            let scale = if native { scale } else { 1.0 };
            nodes.push((ROOT, envelope(role, children, scale)));
        }
        if !nodes.is_empty() || self.focus != Some(focus) {
            updates.push(update(tree_id, initial, focus, nodes));
        }
        // AccessKit resolves focus immediately, so the graft must already have a subtree.
        if !native && initial {
            updates.push(update(TreeId::ROOT, false, GRAFT, vec![]));
        }
        self.scope = Some((root, tree_id));
        self.source_tree = Some(tree.id());
        self.focus = Some(focus);
        self.roots = roots;
        self.scale = scale;
        updates
    }

    fn focus(&self, tree: &UiTree) -> AccessId {
        tree.focused()
            .filter(|id| {
                self.nodes
                    .get(id)
                    .is_some_and(|node| !node.flags.contains(F::DISABLED))
            })
            .map_or(ROOT, access_id)
    }

    fn project(
        &mut self,
        tree: &UiTree,
        roots: &[NodeId],
        text: &mut TextLayoutCache,
        initial: bool,
    ) -> Nodes {
        let mut work = ProjectionWork::default();
        if !initial {
            for (id, change) in tree.a11y_dirty() {
                match change {
                    A11yChange::Full => work.rebuild([id]),
                    A11yChange::Transform => work.pending.push((id, change)),
                }
            }
        }
        if roots != self.roots
            || work
                .pending
                .iter()
                .any(|&(id, _)| tree.layers().contains(id))
        {
            // Changing the stack may also change which existing layer is modal.
            work.rebuild(
                roots
                    .iter()
                    .copied()
                    .filter(|id| tree.layers().contains(*id) || !self.nodes.contains_key(id)),
            );
            work.rebuild(self.roots.iter().copied().filter(|id| !roots.contains(id)));
        }
        let mut transforms = Vec::new();
        let mut output = Vec::new();
        while let Some((id, change)) = work.pending.pop() {
            if change == A11yChange::Transform && work.full.contains(&id) {
                continue;
            }
            let parent = projected_parent(tree, roots, id);
            let rect = tree.bounds(id).unwrap_or_default();
            let origin = [rect.x, rect.y];
            let spatial = spatial(tree, id, rect, parent);
            let semantic = semantic_in_scope(tree, roots, id);
            let geometry_container = tree.transform(id).is_some()
                || tree
                    .style(id)
                    .is_some_and(|style| style.overflow == fret_core::layout::Overflow::Scroll);
            if change == A11yChange::Transform
                && self.nodes.get(&id).is_some_and(|old| {
                    old.parent == parent
                        && semantic.as_ref().is_some_and(|sem| sem.flags == old.flags)
                        && (!geometry_container || old.children.is_empty() || old.scroll.is_some())
                })
            {
                // A later child or label update can still require rebuilding this node.
                transforms.push((id, spatial.1));
                continue;
            }
            work.full.insert(id);
            let old = self.nodes.remove(&id);
            let label = semantic
                .as_ref()
                .and_then(|sem| sem.labelled_by)
                .filter(|&label| label != id);
            self.track_label(id, old.as_ref().and_then(|old| old.label), label);
            let flags = semantic.as_ref().map_or(F::empty(), |sem| sem.flags);
            let changed = old.as_ref().map_or(F::empty(), |old| old.flags) ^ flags;
            if old.is_some() != semantic.is_some() || changed.contains(F::SECRET) {
                work.rebuild(self.label_users.get(&id).into_iter().flatten().copied());
            }
            let parent = semantic.as_ref().and(parent);
            let old_parent = old.as_ref().and_then(|old| old.parent);
            if old_parent != parent {
                work.rebuild(old_parent.into_iter().chain(parent));
            }
            if let Some(old) = &old {
                work.rebuild(
                    old.children
                        .iter()
                        .copied()
                        .filter(|&child| semantic.is_none() || tree.parent(child) != Some(id)),
                );
            }
            let Some(semantic) = semantic else {
                continue;
            };
            let children: Vec<_> = tree
                .children(id)
                .iter()
                .copied()
                .filter(|&child| {
                    !tree.layers().contains(child)
                        && !tree.semantic_flags(child).intersects(EXCLUDED)
                })
                .collect();
            let cascade = changed.intersects(F::SECRET | F::DISABLED | F::READ_ONLY)
                || old.as_ref().is_some_and(|node| node.origin != origin);
            work.rebuild(
                children
                    .iter()
                    .copied()
                    .filter(|child| cascade || !self.nodes.contains_key(child)),
            );

            let mut node = project_node(tree, id, &semantic);
            place(&mut node, spatial);
            if let Some(label) = label.filter(|&label| {
                in_scope(tree, roots, label)
                    && !tree.semantic_flags(label).intersects(EXCLUDED | F::SECRET)
            }) {
                node.set_labelled_by([access_id(label)]);
            }
            let mut child_ids: Vec<_> = children.iter().copied().map(access_id).collect();
            let old_scroll = old
                .as_ref()
                .and_then(|old| old.scroll.as_ref())
                .map(|(id, _)| *id);
            let published_text =
                self.project_text(tree, id, text, &semantic, old.and_then(|old| old.text));
            let text = published_text.map(|(text, runs)| {
                if let Some(edit) = tree
                    .text_edit(id)
                    .filter(|edit| edit.draft() == text.value.as_ref())
                {
                    let selection = edit.selection();
                    let focus = edit.caret();
                    let anchor = if focus == selection.start {
                        selection.end
                    } else {
                        selection.start
                    };
                    let (anchor, focus) = (text.position(anchor), text.position(focus));
                    node.set_text_selection(TextSelection { anchor, focus });
                    if !semantic.flags.contains(F::DISABLED)
                        && (semantic.actions.contains(A::EDIT_TEXT)
                            || semantic.flags.contains(F::READ_ONLY))
                    {
                        node.add_action(Action::SetTextSelection);
                    }
                }
                child_ids.extend(text.runs.iter().map(|run| run.id));
                output.extend(runs);
                text
            });
            // Keep transform updates fixed-size even when the content has thousands of children.
            let scroll = if !child_ids.is_empty() && (geometry_container || old_scroll.is_some()) {
                let scroll = old_scroll.unwrap_or_else(|| synthetic_id(&mut self.next_run));
                let contents = content_id(id);
                let mut container = Node::new(Role::GenericContainer);
                container.set_children([contents]);
                container.set_transform(content_transform(tree, id));
                output.push((scroll, container.clone()));
                node.set_children([scroll]);
                let mut children = Node::new(Role::GenericContainer);
                children.set_children(child_ids);
                output.push((contents, children));
                Some((scroll, container))
            } else {
                node.set_children(child_ids);
                None
            };
            output.push((access_id(id), node.clone()));
            self.nodes.insert(
                id,
                PublishedNode {
                    parent,
                    children,
                    origin,
                    flags,
                    label,
                    text,
                    shell: node,
                    scroll,
                },
            );
        }
        for (id, transform) in transforms {
            if work.full.contains(&id) {
                continue;
            }
            let old = self.nodes.get_mut(&id).expect("projected transform");
            if old.shell.transform() != Some(&transform) {
                old.shell.set_transform(transform);
                output.push((access_id(id), old.shell.clone()));
            }
            let content = content_transform(tree, id);
            if let Some((scroll, projection)) = &mut old.scroll
                && projection.transform() != Some(&content)
            {
                projection.set_transform(content);
                output.push((*scroll, projection.clone()));
            }
        }
        output
    }

    fn track_label(&mut self, id: NodeId, old: Option<NodeId>, new: Option<NodeId>) {
        if old == new {
            return;
        }
        if let Some(old) = old
            && let Some(users) = self.label_users.get_mut(&old)
        {
            users.remove(&id);
            if users.is_empty() {
                self.label_users.remove(&old);
            }
        }
        if let Some(new) = new {
            self.label_users.entry(new).or_default().insert(id);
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
        let value = match tree.kind(id)?.text_content()? {
            TextContent::Plain(text) => text,
            TextContent::Rich(rich) => rich.text.as_str(),
        };
        let rect = tree.bounds(id).unwrap_or_default();
        let mut lines: Vec<_> = cache.semantic_lines(tree, id).collect();
        if lines.is_empty() {
            lines.push((0..value.len(), Rect::new(0.0, 0.0, rect.width, rect.height)));
        }
        Some(PublishedText::build(value, lines, old, &mut self.next_run))
    }

    /// Applies a native request or returns a validated action for the caller's controller.
    #[must_use]
    pub fn action(&self, tree: &mut UiTree, request: ActionRequest) -> ActionResult {
        self.route_action(tree, request)
            .unwrap_or(ActionResult::Ignored)
    }

    fn route_action(&self, tree: &mut UiTree, request: ActionRequest) -> Option<ActionResult> {
        (self.source_tree == Some(tree.id())).then_some(())?;
        let (root, _) = self
            .scope
            .filter(|&(_, tree_id)| tree_id == request.target_tree)?;
        let id = tree.node_for_semantics_id(request.target_node.0)?;
        let published = self.nodes.get(&id)?;
        let semantic = semantic_in_scope(tree, &self.roots, id)?;
        let (_, capability) = ACTIONS
            .into_iter()
            .find(|(action, _)| *action == request.action)?;
        let allowed = if request.action == Action::SetTextSelection {
            !semantic.flags.contains(F::SECRET) && tree.can_interact_in(root, id, Interaction::Read)
        } else {
            tree.semantic_action_allowed(root, id, capability)
        };
        if !allowed {
            return None;
        }
        if !capability.intersects(A::ACTIVATE | A::FOCUS) && tree.marked_range_utf16(id).is_some() {
            return None;
        }
        let action = capability;
        let widget = |numeric| {
            Some(ActionResult::Widget(SemanticActionRequest {
                target: id,
                action,
                numeric,
            }))
        };
        let handled = match (request.action, request.data) {
            (Action::Click, None) => return widget(None),
            (Action::Focus, None) => tree.set_focus_in(root, id),
            (Action::SetTextSelection, Some(ActionData::SetTextSelection(selection))) => {
                let edit = tree.text_edit(id)?;
                let text = published
                    .text
                    .as_ref()
                    .filter(|text| edit.draft() == text.value.as_ref())?;
                let anchor = text.utf16(selection.anchor)?;
                let focus = text.utf16(selection.focus)?;
                tree.set_text_selection_utf16(id, [anchor, focus])
            }
            (Action::ReplaceSelectedText, Some(ActionData::Value(value))) => {
                tree.edit_semantic_text_utf16(root, id, tree.selected_range_utf16(id)?, &value)
            }
            (Action::SetValue, Some(ActionData::Value(value))) => {
                let end = tree.text_edit(id)?.draft().encode_utf16().count();
                tree.edit_semantic_text_utf16(root, id, fret_core::Utf16Range::new(0, end), &value)
            }
            (Action::SetValue | Action::Increment | Action::Decrement, data) => {
                let n = numeric(&semantic)?;
                let value = match (request.action, data) {
                    (Action::SetValue, Some(ActionData::NumericValue(value)))
                        if value.is_finite() =>
                    {
                        value
                    }
                    (Action::Increment, None) if n.step > 0.0 => n.value + n.step,
                    (Action::Decrement, None) if n.step > 0.0 => n.value - n.step,
                    _ => return None,
                }
                .clamp(n.min, n.max);
                return widget(Some(value));
            }
            (Action::Expand | Action::Collapse, None) => return widget(None),
            _ => return None,
        };
        handled.then_some(ActionResult::Handled)
    }
}

fn numeric(semantic: &SemanticsNode) -> Option<SemanticsNumeric> {
    semantic.numeric.filter(|n| {
        n.min <= n.max
            && [n.min, n.max, n.step, n.value]
                .into_iter()
                .all(f64::is_finite)
    })
}

fn access_id(id: NodeId) -> AccessId {
    AccessId(id.semantics_id())
}

// Live slotmap generations are odd, leaving bit 32 free in synthetic IDs.
fn content_id(id: NodeId) -> AccessId {
    AccessId(id.semantics_id() | TEXT_BIT)
}

fn in_scope(tree: &UiTree, roots: &[NodeId], id: NodeId) -> bool {
    ancestors(tree, id).any(|id| roots.contains(&id))
}

fn projected_parent(tree: &UiTree, roots: &[NodeId], id: NodeId) -> Option<NodeId> {
    tree.parent(id).filter(|_| !roots.contains(&id))
}

fn synthetic_id(next: &mut u64) -> AccessId {
    *next += 1;
    AccessId(TEXT_BIT | (*next & u64::from(u32::MAX)) | ((*next >> 32) << 33))
}

fn spatial(tree: &UiTree, id: NodeId, rect: Rect, parent: Option<NodeId>) -> Spatial {
    let parent = parent.and_then(|id| tree.bounds(id)).unwrap_or_default();
    let local = tree.local_affine(id).map_or(Affine::IDENTITY, |matrix| {
        Affine::new(matrix.to_cols_array().map(f64::from))
    });
    let transform = Affine::translate((-f64::from(parent.x), -f64::from(parent.y)))
        * local
        * Affine::translate((f64::from(rect.x), f64::from(rect.y)));
    (Rect::new(0.0, 0.0, rect.width, rect.height), transform)
}

fn content_transform(tree: &UiTree, id: NodeId) -> Affine {
    let [x, y] = tree.scroll_offset(id).map(f64::from);
    Affine::translate((-x, -y))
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
        tree.parent(id).filter(|_| !tree.layers().contains(id))
    })
}

fn semantic_in_scope(tree: &UiTree, roots: &[NodeId], id: NodeId) -> Option<SemanticsNode> {
    if !in_scope(tree, roots, id) {
        return None;
    }
    tree.semantic_node(id)
        .filter(|sem| !sem.flags.intersects(EXCLUDED))
}

fn envelope(role: Role, children: Vec<AccessId>, scale: f64) -> Node {
    let mut node = Node::new(role);
    node.set_children(children);
    node.set_transform(Affine::scale(scale));
    node
}

fn update(tree_id: TreeId, initial: bool, focus: AccessId, nodes: Nodes) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: initial.then(|| TreeInfo::new(ROOT)),
        tree_id,
        focus,
    }
}

fn role(semantic: &SemanticsNode) -> Role {
    use SemanticsRole as R;
    match semantic.role {
        R::Auto | R::Box if semantic.flags.contains(F::MODAL) => Role::Dialog,
        R::Auto | R::Box => Role::GenericContainer,
        R::Text => Role::Label,
        R::TextInput if semantic.flags.contains(F::SECRET) => Role::PasswordInput,
        R::TextInput => Role::TextInput,
        R::Button => Role::Button,
        R::Image => Role::Image,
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
        _ => Role::GenericContainer,
    }
}

fn bounds(rect: Rect) -> accesskit::Rect {
    let [x, y, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
    accesskit::Rect::new(x, y, x + width, y + height)
}

fn project_node(tree: &UiTree, id: NodeId, semantic: &SemanticsNode) -> Node {
    let flags = semantic.flags;
    let role = role(semantic);
    let mut node = Node::new(role);
    let label = semantic.label.as_deref();
    if let Some(label) = label.filter(|_| role != Role::Label) {
        node.set_label(label);
    }
    let fallback = label.filter(|_| role == Role::Label);
    if let Some(value) = semantic.value.as_deref().or(fallback) {
        node.set_value(value);
    }
    if let Some(description) = &semantic.description {
        node.set_description(description.as_str());
    }
    if let Some(test_id) = &semantic.test_id {
        node.set_author_id(test_id.as_str());
    }
    if tree.style(id).is_some_and(|style| style.clips_children()) {
        node.set_clips_children();
    }
    for (flag, set) in BOOL_FIELDS {
        if flags.contains(flag) {
            set(&mut node);
        }
    }
    if flags.contains(F::MIXED) {
        node.set_toggled(Toggled::Mixed);
    } else if flags.contains(F::CHECKED) || role == Role::CheckBox {
        let toggled = if flags.contains(F::CHECKED) {
            Toggled::True
        } else {
            Toggled::False
        };
        node.set_toggled(toggled);
    }
    let caps = semantic.actions;
    if flags.contains(F::EXPANDED) || caps.intersects(A::EXPAND | A::COLLAPSE) {
        node.set_expanded(flags.contains(F::EXPANDED));
    }
    if flags.contains(F::SELECTED)
        || matches!(role, Role::ListBoxOption | Role::TreeItem | Role::Tab)
    {
        node.set_selected(flags.contains(F::SELECTED));
    }
    let numeric = numeric(semantic);
    if let Some(n) = numeric {
        node.set_numeric_value(n.value);
        node.set_min_numeric_value(n.min);
        node.set_max_numeric_value(n.max);
        node.set_numeric_value_step(n.step);
    }
    for (action, cap) in ACTIONS {
        if !caps.contains(cap) || action == Action::SetTextSelection {
            continue;
        }
        if cap.intersects(A::INCREMENT | A::DECREMENT) && !numeric.is_some_and(|n| n.step > 0.0) {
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

#[derive(Debug)]
struct TextRun {
    id: AccessId,
    bytes: Range<usize>,
    lengths: Vec<u8>,
}
#[derive(Debug)]
struct PublishedText {
    value: Box<str>,
    runs: Vec<TextRun>,
    lines: Vec<(Range<usize>, Rect)>,
}

impl PublishedText {
    fn build(
        value: &str,
        lines: Vec<(Range<usize>, Rect)>,
        old: Option<Self>,
        next_id: &mut u64,
    ) -> (Self, Nodes) {
        if let Some(old) = old
            && old.value.as_ref() == value
            && old.lines == lines
        {
            return (old, Vec::new());
        }
        let mut nodes = Nodes::new();
        let mut previous_line = None;
        let runs = semantic_text_runs(value, &lines)
            .into_iter()
            .map(|run| {
                let id = synthetic_id(next_id);
                let mut node = Node::new(Role::TextRun);
                node.set_value(&value[run.bytes.clone()]);
                node.set_bounds(bounds(lines[run.line].1));
                node.set_character_lengths(run.lengths.clone());
                node.set_word_starts(run.word_starts);
                if previous_line == Some(run.line)
                    && let Some((previous_id, previous)) = nodes.last_mut()
                {
                    node.set_previous_on_line(*previous_id);
                    previous.set_next_on_line(id);
                }
                previous_line = Some(run.line);
                nodes.push((id, node));
                TextRun {
                    id,
                    bytes: run.bytes,
                    lengths: run.lengths,
                }
            })
            .collect();
        (
            Self {
                value: value.into(),
                runs,
                lines,
            },
            nodes,
        )
    }

    fn position(&self, byte: usize) -> TextPosition {
        let index = self
            .runs
            .partition_point(|run| run.bytes.end <= byte)
            .min(self.runs.len() - 1);
        let run = &self.runs[index];
        let character_index = run
            .lengths
            .iter()
            .scan(run.bytes.start, |end, len| {
                *end += usize::from(*len);
                Some(*end)
            })
            .take_while(|&end| end <= byte)
            .count();
        TextPosition {
            node: run.id,
            character_index,
        }
    }

    fn utf16(&self, position: TextPosition) -> Option<usize> {
        let run = self.runs.iter().find(|run| run.id == position.node)?;
        let offset: usize = run
            .lengths
            .get(..position.character_index)?
            .iter()
            .map(|&len| usize::from(len))
            .sum();
        let byte = run.bytes.start + offset;
        Some(self.value[..byte].encode_utf16().count())
    }
}
