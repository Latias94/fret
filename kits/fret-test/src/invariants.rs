use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    time::Duration,
};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    A11yFrame, Accessibility, GraftTarget,
    accesskit::{Live, Node, NodeId as AccessId, Role, TreeId, TreeUpdate, Uuid},
};
use fret_core::{
    NodeEligibility, NodeId, OccupantId, SeatId, UiTree,
    behaviors::Interaction,
    semantics::{A11yAnnouncementCursor, LiveAnnouncement, LiveRegion, SemanticsFlags},
    text::TextLayoutCache,
};
use fret_data::patch::MountedBlueprint;

use crate::FretTester;

#[cfg(any(feature = "stateful", test))]
mod replay;
#[cfg(any(feature = "stateful", test))]
pub(super) use replay::ReplayAudit;

const GRAFT: TreeId = TreeId(Uuid::from_u128(1));
const ROOT_ACCESS_ID: AccessId = AccessId(0);

#[derive(Debug)]
pub(super) struct SurfaceAudit {
    bridge: Accessibility,
    consumer: Option<Tree>,
    controls: HashSet<NodeId>,
    parts: HashSet<NodeId>,
    occupants: HashMap<NodeId, (OccupantId, u64)>,
    clock: Duration,
    announcements: Announcements,
}

impl Default for SurfaceAudit {
    fn default() -> Self {
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        Self {
            bridge,
            consumer: None,
            controls: HashSet::new(),
            parts: HashSet::new(),
            occupants: HashMap::new(),
            clock: Duration::ZERO,
            announcements: Announcements::default(),
        }
    }
}

impl FretTester {
    /// Audits retained topology and references, then replays the current surface's AccessKit
    /// publication into a persistent consumer. Call after each operation's settled frame.
    pub fn assert_surface_invariants(&mut self) {
        self.assert_surface_invariants_with_a11y(A11yFrame::default(), |_, _| {}, |_, _| {});
    }

    pub(crate) fn assert_surface_invariants_with_a11y(
        &mut self,
        mut frame: A11yFrame<'_>,
        stage: impl Fn(&UiTree, &mut Accessibility),
        expected_publication: impl FnOnce(&Accessibility, &mut [TreeUpdate]),
    ) {
        self.assert_retained_invariants();
        let audit = self.surface_audit.as_mut().unwrap();
        let target = GraftTarget {
            tree_id: GRAFT,
            scale: f64::from(self.scale_factor),
        };
        frame.dt = self.elapsed - audit.clock;
        audit.clock = self.elapsed;
        let announcement = audit
            .announcements
            .collect(&self.tree, self.root, audit.clock);

        stage(&self.tree, &mut audit.bridge);
        let updates =
            audit
                .bridge
                .update_with_dt(&self.tree, self.root, &mut self.text, target, frame);
        let mut reference = Accessibility::default();
        reference.set_active(true);
        stage(&self.tree, &mut reference);
        let mut full = reference.update(&self.tree, self.root, &mut self.text, target);
        audit.expect_unfocused_meters(&self.tree, self.root, &reference, &mut full, frame);
        expected_publication(&reference, &mut full);
        if let Some(message) = announcement {
            append_announcement(&mut full, message);
        }

        audit.apply(updates);
        audit.compare(&reference, full);
    }

    fn assert_retained_invariants(&mut self) {
        assert_retained_topology(&self.tree);
        let tree = &self.tree;
        live(tree, self.root, "surface root");
        if let Some(mount) = &self.mounted {
            assert_eq!(mount.root(), self.root);
            assert_mount_invariants(tree, mount);
        }
        assert_interaction_refs(tree);

        let audit = self.surface_audit.get_or_insert_with(Box::default);
        let mut controls = HashSet::new();
        let mut parts = HashSet::new();
        let mut semantics_ids = HashSet::new();
        let mut occupants = HashMap::new();
        for node in tree.node_ids() {
            let occupant = tree.occupant_id(node).expect("live occupant");
            let semantic = tree.semantics_id(node);
            assert!(
                semantics_ids.insert(semantic),
                "duplicate retained semantics ID"
            );
            assert_eq!(
                tree.node_for_semantics_id(semantic),
                Some(node),
                "semantic ID reverse lookup"
            );
            occupants.insert(node, (occupant, semantic));
            if let Some(control) = self.base.control(node) {
                controls.insert(node);
                let state = self.base.state(control).expect("live Base controller");
                assert_eq!(state.node(), node);
                for binding in state.parts() {
                    live(tree, binding.node, "Base part");
                    assert_eq!(binding.owner.control, control);
                    assert_eq!(self.base.part_owner(binding.node), Some(binding.owner));
                }
            }
            if let Some(owner) = self.base.part_owner(node) {
                parts.insert(node);
                let state = self
                    .base
                    .state(owner.control)
                    .expect("live Base part owner");
                live(tree, state.node(), "Base part owner");
                assert!(
                    state
                        .parts()
                        .iter()
                        .any(|part| part.node == node && part.owner == owner)
                        || self
                            .base
                            .tree_view(owner.control)
                            .is_some_and(|view| view.row_key(node).is_some()),
                    "unregistered Base part {node:?}"
                );
            }
        }
        for node in audit.controls.difference(&controls) {
            assert_eq!(self.base.control(*node), None, "retired Base controller");
        }
        for node in audit.parts.difference(&parts) {
            assert_eq!(self.base.part_owner(*node), None, "retired Base part");
        }
        for (&node, &previous) in &audit.occupants {
            if let Some(&current) = occupants.get(&node) {
                assert_occupant_transition(previous, current);
                if current == previous {
                    continue;
                }
            }
            assert_retired_identity(tree, previous.0, previous.1);
        }
        audit.controls = controls;
        audit.parts = parts;
        audit.occupants = occupants;
    }

    #[cfg(any(test, feature = "stateful"))]
    pub(crate) fn surface_audit_node(&self, target: NodeId) -> Option<NodeRef<'_>> {
        let audit = self.surface_audit.as_ref()?;
        audit
            .consumer
            .as_ref()?
            .state()
            .node_by_tree_local_id(audit.bridge.published_id(target)?, GRAFT)
    }

    #[cfg(any(test, feature = "stateful"))]
    pub(crate) fn dispatch_surface_audit_accesskit_action(
        &mut self,
        target: NodeId,
        action: fret_a11y::accesskit::Action,
        data: Option<fret_a11y::accesskit::ActionData>,
    ) -> Option<bool> {
        let (target_node, target_tree) = self.surface_audit_node(target)?.locate();
        let result = self.replay_surface_audit_action(fret_a11y::accesskit::ActionRequest {
            action,
            target_tree,
            target_node,
            data,
        });
        let handled = match result {
            fret_a11y::ActionResult::Widget(request) => self.run_semantic_action(request),
            fret_a11y::ActionResult::Handled => true,
            fret_a11y::ActionResult::TextEdited(target) => {
                self.base.notify_text_edited(
                    &mut self.tree,
                    &mut self.store,
                    self.root,
                    target,
                    fret_core::ChangeSource::Programmatic,
                );
                true
            }
            _ => false,
        };
        Some(handled)
    }

    #[cfg(any(test, feature = "stateful"))]
    pub(crate) fn replay_surface_audit_action(
        &mut self,
        request: fret_a11y::accesskit::ActionRequest,
    ) -> fret_a11y::ActionResult {
        self.surface_audit
            .as_ref()
            .expect("published AccessKit surface")
            .bridge
            .action(&mut self.tree, request)
    }

    #[cfg(any(test, feature = "stateful"))]
    pub(crate) fn surface_audit_reveal_key(
        &self,
        reveal: fret_a11y::VirtualReveal,
    ) -> Option<&str> {
        self.surface_audit
            .as_ref()?
            .bridge
            .virtual_reveal_key(&self.tree, reveal)
    }

    /// Compares local border boxes on the tested surface against a full Taffy solve
    /// with empty layout and text caches. Open layers with unavailable sizing anchors
    /// can retain a previous fit and are excluded from this comparison.
    pub fn assert_layout_equivalent(&mut self) {
        let mut text = TextLayoutCache::new();
        *text.font_collection_mut() = self.text.font_collection().clone();
        for (node, expected) in self.tree.clean_layout_rects(
            Some(self.root),
            self.viewport,
            &mut text,
            self.scale_factor,
        ) {
            let actual = self.tree.local_bounds(node).expect("laid-out node");
            let values = |rect: fret_render::Rect| [rect.x, rect.y, rect.width, rect.height];
            assert!(
                values(actual)
                    .into_iter()
                    .zip(values(expected))
                    .all(|(actual, expected)| { (actual - expected).abs() <= 0.001 }),
                "incremental layout differs for {node:?} ({:?}): {actual:?} vs {expected:?}",
                self.tree.key(node)
            );
        }
    }
}

fn assert_occupant_transition(previous: (OccupantId, u64), current: (OccupantId, u64)) {
    assert!(
        current.0.epoch >= previous.0.epoch,
        "occupant epoch regressed"
    );
    assert_eq!(
        current.0.epoch == previous.0.epoch,
        current.1 == previous.1,
        "occupant epoch and semantic ID must rotate together"
    );
}

pub(super) fn assert_retired_identity(tree: &UiTree, occupant: OccupantId, semantic: u64) {
    assert!(
        !occupant.is_live_in(tree),
        "retired occupant credential still resolves"
    );
    assert_eq!(
        tree.node_for_semantics_id(semantic),
        None,
        "retired semantic ID still resolves"
    );
}

/// Audits every retained tree component, including detached layer roots and parked rows.
pub fn assert_retained_topology(tree: &UiTree) {
    let mut visited = HashSet::new();
    let mut pending: Vec<_> = tree
        .node_ids()
        .filter(|&node| tree.parent(node).is_none())
        .collect();
    while let Some(node) = pending.pop() {
        live(tree, node, "topology");
        assert!(visited.insert(node), "node visited twice: {node:?}");
        for &child in tree.children(node) {
            assert_eq!(tree.parent(child), Some(node), "bad parent of {child:?}");
            pending.push(child);
        }
    }
    assert_eq!(
        visited.len(),
        tree.len(),
        "orphaned nodes or a parent cycle"
    );
}

/// Checks the live references of a document mount or a bound virtual row mount.
pub fn assert_mount_invariants(tree: &UiTree, mount: &MountedBlueprint) {
    assert_eq!(mount.tree_id(), tree.id());
    live(tree, mount.root(), "mount root");
    live(tree, mount.presenting_surface(), "mount surface");
    let mut reachable = HashSet::new();
    let mut pending = vec![mount.root()];
    while let Some(node) = pending.pop() {
        if reachable.insert(node) {
            pending.extend_from_slice(tree.children(node));
        }
    }
    for node in mount.live_nodes() {
        live(tree, node, "authored node");
        assert!(
            reachable.contains(&node),
            "authored node {node:?} is outside its mount root"
        );
    }
}

/// Checks bound keys against the window budget and all resident slots against pool capacity.
pub fn assert_virtual_pool_bounds<Key: Eq + Hash>(
    keys: impl IntoIterator<Item = Key>,
    visible: usize,
    overscan: usize,
    pins: usize,
    resident: usize,
    capacity: usize,
) {
    let mut bound = HashSet::new();
    for key in keys {
        assert!(bound.insert(key), "duplicate mounted row key");
    }
    assert!(
        bound.len() <= visible + overscan + pins,
        "bound rows exceed the window budget"
    );
    assert!(
        bound.len() <= resident && resident <= capacity,
        "bound and parked slots exceed pool capacity"
    );
}

fn live(tree: &UiTree, node: NodeId, owner: &str) {
    assert!(
        tree.kind(node).is_some(),
        "{owner} refers to retired {node:?}"
    );
}

fn assert_interaction_refs(tree: &UiTree) {
    for (seat, node) in tree.focused_seats() {
        live(tree, node, "focused node");
        assert!(
            tree.eligibility(node).is_focus_eligible(),
            "ineligible focus {node:?}"
        );
        if let Some(surface) = tree.focus_surface(seat) {
            live(tree, surface, "focused surface");
            assert!(
                tree.can_interact_for_seat(surface, seat, node, Interaction::Focus),
                "ineligible focus {node:?} on {surface:?}"
            );
        }
    }
    let mut captured = HashSet::new();
    for (device, surface, capture) in tree.pointer_captures_with_devices() {
        live(tree, surface, "capture surface");
        live(tree, capture.target, "pointer capture");
        assert!(
            captured.insert((device, capture.id)),
            "duplicate pointer capture for {device:?}, {:?}",
            capture.id
        );
    }
    assert_eq!(
        captured.len(),
        tree.eligible_pointer_captures().count(),
        "ineligible pointer capture"
    );
    if let Some(drag) = tree.drag_session() {
        assert!(drag.is_live());
        let origin = drag.origin();
        if origin.tree == tree.id() {
            live(tree, origin.root, "drag origin");
            live(tree, drag.source(), "drag source");
        }
    }
    if let Some((target, _)) = tree.drag_over() {
        live(tree, target, "drag destination");
        assert!(tree.drag_session().is_some());
    }
    let mut layers = HashSet::new();
    for layer in tree.layers().paint_order() {
        live(tree, layer.root, "layer root");
        assert!(layers.insert(layer.root), "duplicate open layer");
        let surface = tree.layer_surface(layer.root).expect("open layer surface");
        live(tree, surface, "layer surface");
        if let Some(parent) = layer.parent_layer {
            assert_eq!(tree.layer_surface(parent), Some(surface));
        }
        for node in [layer.anchor, layer.initial_focus].into_iter().flatten() {
            live(tree, node, "layer endpoint");
        }
    }
}

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef<'_>) {}
    fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
}

#[derive(Debug, Default)]
struct Announcements {
    cursor: Option<(NodeId, A11yAnnouncementCursor)>,
    occupant: Option<OccupantId>,
    polite: Option<(Duration, LiveAnnouncement)>,
    assertive: Option<(Duration, LiveAnnouncement)>,
}

impl Announcements {
    fn collect(&mut self, tree: &UiTree, root: NodeId, now: Duration) -> Option<LiveAnnouncement> {
        if self
            .cursor
            .as_ref()
            .is_none_or(|(surface, _)| *surface != root)
        {
            self.cursor = Some((root, tree.subscribe_a11y_announcements(root)));
        }
        let occupant = tree.occupant_id(root);
        let flags = tree.semantic_flags(root);
        if self.occupant != occupant
            || !NodeEligibility::projects_semantics(flags)
            || flags.contains(SemanticsFlags::SECRET)
        {
            self.occupant = occupant;
            self.polite = None;
            self.assertive = None;
        }
        for message in self.cursor.as_mut().unwrap().1.pull(tree) {
            let (lane, interval) = match message.priority {
                LiveRegion::Polite => (&mut self.polite, Duration::from_secs(1)),
                LiveRegion::Assertive => (&mut self.assertive, Duration::from_millis(400)),
            };
            let (due, _) = lane.get_or_insert_with(|| (now + interval, message.clone()));
            *lane = Some((*due, message));
        }
        [&mut self.assertive, &mut self.polite]
            .into_iter()
            .find(|lane| lane.as_ref().is_some_and(|(due, _)| now >= *due))?
            .take()
            .map(|(_, message)| message)
    }
}

fn append_announcement(updates: &mut [TreeUpdate], message: LiveAnnouncement) {
    let (role, live) = match message.priority {
        LiveRegion::Polite => (Role::Status, Live::Polite),
        LiveRegion::Assertive => (Role::Alert, Live::Assertive),
    };
    let mut node = Node::new(role);
    node.set_live(live);
    node.set_live_atomic();
    node.set_label(message.text.replace('\u{fffc}', ""));
    let update = updates
        .iter_mut()
        .find(|update| update.tree_id == GRAFT)
        .unwrap();
    let id = AccessId(u64::MAX);
    let (_, root) = update
        .nodes
        .iter_mut()
        .find(|(id, _)| *id == ROOT_ACCESS_ID)
        .unwrap();
    root.push_child(id);
    update.nodes.push((id, node));
}

impl SurfaceAudit {
    fn apply(&mut self, updates: Vec<TreeUpdate>) {
        for update in updates {
            if let Some(consumer) = &mut self.consumer {
                consumer.update_and_process_changes(update, &mut IgnoreChanges);
            } else {
                self.consumer = Some(Tree::new(update, true));
            }
            assert_consumer(self.consumer.as_ref().unwrap());
        }
    }

    fn expect_unfocused_meters(
        &self,
        tree: &UiTree,
        root: NodeId,
        reference: &Accessibility,
        full: &mut [TreeUpdate],
        frame: A11yFrame<'_>,
    ) {
        let Some(consumer) = &self.consumer else {
            return;
        };
        let focus = tree.focused().filter(|_| {
            tree.window_has_focus(root) && tree.focus_surface(SeatId::PRIMARY) == Some(root)
        });
        for update in full.iter_mut().filter(|update| update.tree_id == GRAFT) {
            for (id, expected) in update
                .nodes
                .iter_mut()
                .filter(|(_, node)| node.role() == Role::Meter)
            {
                let Some(node) = reference.published_node(GRAFT, *id) else {
                    continue;
                };
                if focus == Some(node) || frame.values.iter().any(|(target, _)| *target == node) {
                    continue;
                }
                let Some(previous) = self
                    .bridge
                    .published_id(node)
                    .and_then(|id| consumer.state().node_by_tree_local_id(id, GRAFT))
                else {
                    continue;
                };
                let previous = previous.data();
                if previous.role() == Role::Meter
                    && previous.numeric_value().is_some() == expected.numeric_value().is_some()
                    && previous.value().is_some() == expected.value().is_some()
                    && previous.min_numeric_value() == expected.min_numeric_value()
                    && previous.max_numeric_value() == expected.max_numeric_value()
                {
                    if let Some(value) = previous.numeric_value() {
                        expected.set_numeric_value(value);
                    }
                    if let Some(value) = previous.value() {
                        expected.set_value(value);
                    }
                }
            }
        }
    }

    fn compare(&self, reference: &Accessibility, full: Vec<TreeUpdate>) {
        let mut expected = SurfaceAudit::default();
        expected.apply(full);
        let actual = self
            .consumer
            .as_ref()
            .expect("initial AccessKit publication")
            .state();
        let expected = expected.consumer.as_ref().unwrap().state();
        assert!(
            actual.subtree_root(GRAFT).is_some(),
            "surface graft was not published"
        );

        let mut expected_ids = HashMap::new();
        let mut pairs = Vec::new();
        let mut pending = vec![(actual.root(), expected.root())];
        while let Some((current, fresh)) = pending.pop() {
            let (current_id, current_tree) = current.locate();
            let (fresh_id, fresh_tree) = fresh.locate();
            assert_eq!(
                current_tree, fresh_tree,
                "AccessKit graft differs from fresh projection"
            );
            assert_eq!(
                self.bridge.published_node(current_tree, current_id),
                reference.published_node(fresh_tree, fresh_id),
                "AccessKit node owner differs from fresh projection at {current_id:?}",
            );
            assert_eq!(
                current.role(),
                fresh.role(),
                "AccessKit node role at {current_id:?}"
            );
            assert_eq!(
                current.child_ids().len(),
                fresh.child_ids().len(),
                "AccessKit child count at {current_id:?} ({:?})",
                current.role()
            );
            assert!(
                expected_ids
                    .insert(fresh.locate(), current.locate())
                    .is_none()
            );
            pending.extend(current.children().zip(fresh.children()));
            pairs.push((current, fresh));
        }
        let address = |node: NodeRef<'_>| expected_ids[&node.locate()];
        assert_eq!(
            actual.focus_in_tree().locate(),
            address(expected.focus_in_tree()),
            "AccessKit keyboard focus differs from fresh projection",
        );
        assert_eq!(
            actual.focus().map(|node| node.locate()),
            expected.focus().map(address),
            "AccessKit resolved focus differs from fresh projection",
        );
        for (current, fresh) in pairs {
            let (_, tree) = fresh.locate();
            let rebase = |id| expected_ids[&(id, tree)].0;
            let data = rebase_node(fresh.data().clone(), rebase);
            assert_eq!(
                *current.data(),
                data,
                "AccessKit node payload differs from fresh projection at {:?} ({:?})",
                current.locate(),
                current.role(),
            );
        }
    }
}

// AccessKit allocates node addresses independently for each bridge. Relations are local to
// each graft, including the text positions stored in an editor's selection.
fn rebase_node(mut node: Node, rebase: impl Fn(AccessId) -> AccessId) -> Node {
    macro_rules! rebase_list {
        ($($get:ident => $set:ident),* $(,)?) => {$(
            if !node.$get().is_empty() {
                node.$set(node.$get().iter().copied().map(&rebase).collect::<Vec<_>>());
            }
        )*};
    }
    macro_rules! rebase_relation {
        ($($get:ident => $set:ident),* $(,)?) => {$(
            if let Some(id) = node.$get() {
                node.$set(rebase(id));
            }
        )*};
    }
    rebase_list!(
        children => set_children,
        controls => set_controls,
        described_by => set_described_by,
        details => set_details,
        flow_to => set_flow_to,
        labelled_by => set_labelled_by,
        owns => set_owns,
        radio_group => set_radio_group,
    );
    rebase_relation!(
        active_descendant => set_active_descendant,
        error_message => set_error_message,
        in_page_link_target => set_in_page_link_target,
        member_of => set_member_of,
        next_on_line => set_next_on_line,
        popup_for => set_popup_for,
        previous_on_line => set_previous_on_line,
    );
    if let Some(&selection) = node.text_selection() {
        let mut selection = selection;
        selection.anchor.node = rebase(selection.anchor.node);
        selection.focus.node = rebase(selection.focus.node);
        node.set_text_selection(selection);
    }
    node
}

fn assert_consumer(consumer: &Tree) {
    let state = consumer.state();
    let mut visited = HashSet::new();
    let mut pending = vec![state.root()];
    while let Some(node) = pending.pop() {
        assert!(visited.insert(node.id()), "duplicate AccessKit node");
        if let Some(target) = node.data().active_descendant() {
            let (_, tree_id) = state.locate_node(node.id()).unwrap();
            assert!(
                state.node_by_tree_local_id(target, tree_id).is_some(),
                "dangling AccessKit active_descendant {target:?} on {:?}",
                node.id(),
            );
        }
        if let Some(subtree) = node.data().tree_id() {
            // A root-only incremental update can clear the graft root's parent link in
            // AccessKit 0.39. The graft still references the subtree through its tree ID.
            assert!(node.child_ids().eq(state.subtree_root(subtree)));
            if let Some(child) = node.children().next() {
                assert_eq!(state.locate_node(child.id()).unwrap().1, subtree);
                if let Some((parent, index)) = child.parent_and_index() {
                    assert_eq!((parent.id(), index), (node.id(), 0));
                }
                pending.push(child);
            }
            continue;
        }
        for (index, child) in node.children().enumerate() {
            assert_eq!(
                child
                    .parent_and_index()
                    .map(|(parent, position)| (parent.id(), position)),
                Some((node.id(), index))
            );
            pending.push(child);
        }
    }
    assert!(
        visited.contains(&state.focus_id_in_tree()),
        "unreachable AccessKit focus"
    );
    if let Some(focused) = state.focus() {
        assert!(
            visited.contains(&focused.id()),
            "unreachable AccessKit active descendant"
        );
    }
}

#[cfg(test)]
mod tests {
    use fret_a11y::accesskit::TreeInfo;
    use fret_core::{
        ActionId, EventKind, FocusMode, InputDeviceId, InputEvent, NodeKind, NodeStyle,
        PointerButton, PointerId, UiAction,
        input::{PointerDispatchOptions, PointerPhase},
        layout::{FlexDirection, Length},
        semantics::{SemanticsNode, SemanticsRole},
    };
    use fret_data::DataStore;
    use fret_data::parse_blueprint;

    use super::*;

    #[test]
    fn distinct_mice_can_capture_and_cancel_independently() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.flex_direction = FlexDirection::Row;
            }),
        );
        let [left, right] = [1, 2].map(|id| {
            let target = tree
                .spawn_child(
                    root,
                    NodeKind::Box,
                    NodeStyle::default().with(|style| {
                        style.width = Length::Px(40.0);
                        style.height = Length::Px(30.0);
                        style.focus_mode = FocusMode::All;
                    }),
                )
                .unwrap();
            tree.set_event_actions(
                target,
                &[
                    (EventKind::Click, ActionId(id)),
                    (EventKind::Cancel, ActionId(id)),
                ],
            );
            target
        });
        let mut ui = FretTester::new(tree, DataStore::new(), root, (90.0, 40.0));
        ui.layout();
        let mouse = PointerId::Mouse;
        let devices = [InputDeviceId(1), InputDeviceId(2)];
        let dispatch = |tree: &mut UiTree, device, event| {
            tree.dispatch_with_pointer_options(
                root,
                event,
                Default::default(),
                PointerDispatchOptions {
                    device: Some(device),
                    ..Default::default()
                },
            )
        };
        for (index, (device, target)) in devices.into_iter().zip([left, right]).enumerate() {
            let seat = SeatId(index as u32);
            ui.tree.set_pointer_device_seat(device, seat);
            let bounds = ui.tree.bounds(target).unwrap();
            let point = [bounds.x + 10.0, bounds.y + 10.0];
            let response = dispatch(
                &mut ui.tree,
                device,
                PointerPhase::Down(PointerButton::Primary).at(mouse, point),
            );
            assert_eq!(
                (response.target, response.seat, response.pointer_device),
                (Some(target), seat, device)
            );
            assert_eq!(
                ui.tree
                    .pointer_capture_for_device(device, mouse)
                    .unwrap()
                    .target,
                target
            );
        }
        ui.assert_surface_invariants();
        let response = dispatch(
            &mut ui.tree,
            devices[0],
            InputEvent::PointerCancel { id: mouse },
        );
        assert_eq!(
            (response.seat, response.pointer_device),
            (SeatId::PRIMARY, devices[0])
        );
        assert!(
            ui.tree
                .pointer_capture_for_device(devices[0], mouse)
                .is_none()
        );
        assert_eq!(
            ui.tree
                .pointer_capture_for_device(devices[1], mouse)
                .unwrap()
                .target,
            right
        );
        let actions: Vec<_> = ui.tree.drain_actions().collect();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { source, action: ActionId(1), .. }] if *source == left)
        );
        ui.assert_surface_invariants();
    }

    #[test]
    #[should_panic(expected = "occupant epoch and semantic ID must rotate together")]
    fn occupant_oracle_rejects_a_skipped_epoch_advance() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let previous = (tree.occupant_id(node).unwrap(), tree.semantics_id(node));
        tree.retire_occupant(node).unwrap();
        assert_occupant_transition(previous, (previous.0, tree.semantics_id(node)));
    }

    #[test]
    #[should_panic(expected = "retired semantic ID still resolves")]
    fn occupant_oracle_rejects_a_semantic_id_retained_across_rebind() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let previous = tree.occupant_id(node).unwrap();
        tree.retire_occupant(node).unwrap();
        assert_retired_identity(&tree, previous, tree.semantics_id(node));
    }

    #[test]
    #[should_panic(expected = "AccessKit node payload differs from fresh projection")]
    fn consumer_rejects_a_stale_active_descendant_that_still_exists() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let owner = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let old = tree
            .spawn_child(owner, NodeKind::Text("Old".into()), NodeStyle::default())
            .unwrap();
        let new = tree
            .spawn_child(owner, NodeKind::Text("New".into()), NodeStyle::default())
            .unwrap();
        let project = |tree: &mut UiTree, target| {
            tree.node_mut(owner)
                .unwrap()
                .set_semantics(Some(SemanticsNode::default().with(|node| {
                    node.role = SemanticsRole::ListBox;
                    node.active_descendant = Some(target);
                })))
                .unwrap();
        };
        project(&mut tree, old);
        let mut ui = FretTester::new(tree, DataStore::new(), root, (80.0, 40.0));
        ui.layout();
        ui.assert_surface_invariants();
        project(&mut ui.tree, new);
        omit_accesskit_update(&mut ui, owner, false);
    }

    #[test]
    #[should_panic(expected = "dangling AccessKit active_descendant")]
    fn consumer_rejects_dangling_active_descendant() {
        let root = AccessId(0);
        let mut node = Node::new(Role::Tree);
        node.set_active_descendant(AccessId(42));
        let consumer = Tree::new(
            TreeUpdate {
                nodes: vec![(root, node)],
                tree: Some(TreeInfo::new(root)),
                tree_id: TreeId::ROOT,
                focus: root,
            },
            true,
        );
        assert_eq!(
            consumer.state().focus().unwrap().id(),
            consumer.state().root_id()
        );
        assert_consumer(&consumer);
    }

    #[test]
    #[should_panic(expected = "AccessKit keyboard focus differs from fresh projection")]
    fn consumer_rejects_stale_but_live_focus_after_an_omitted_update() {
        let mut ui = FretTester::mount(
            parse_blueprint(
                r#"@fret(1)
export component Main() {
    col() {
        text_input(key: "old")
        text_input(key: "new")
    }
}
"#,
            )
            .unwrap(),
            "Main",
            (60.0, 60.0),
            &[],
        )
        .unwrap();
        ui.layout();
        let root = ui.root();
        let old = ui.tree.find_by_key(root, "old").unwrap();
        let new = ui.tree.find_by_key(root, "new").unwrap();
        assert!(ui.tree.set_focus_in(root, old));
        ui.assert_surface_invariants();
        assert!(ui.tree.set_focus_in(root, new));
        compare_unmodified_consumer(&mut ui);
    }

    #[test]
    #[should_panic(expected = "AccessKit node payload differs from fresh projection")]
    fn consumer_rejects_stale_label() {
        omit_payload_change(
            |ui, node| {
                let mut semantics = ui.tree.authored_semantics(node).unwrap().clone();
                semantics.label = Some("Replacement label".into());
                ui.tree
                    .node_mut(node)
                    .unwrap()
                    .set_semantics(Some(semantics))
                    .unwrap();
            },
            false,
        );
    }

    #[test]
    #[should_panic(expected = "AccessKit node payload differs from fresh projection")]
    fn consumer_rejects_stale_value() {
        omit_payload_change(
            |ui, node| {
                let mut semantics = ui.tree.authored_semantics(node).unwrap().clone();
                semantics.value = Some("Replacement value".into());
                ui.tree
                    .node_mut(node)
                    .unwrap()
                    .set_semantics(Some(semantics))
                    .unwrap();
            },
            false,
        );
    }

    #[test]
    #[should_panic(expected = "AccessKit node payload differs from fresh projection")]
    fn consumer_rejects_stale_bounds() {
        omit_payload_change(
            |ui, node| {
                ui.tree
                    .node_mut(node)
                    .unwrap()
                    .edit_style(|style| style.width = Length::Px(100.0))
                    .unwrap();
            },
            false,
        );
    }

    #[test]
    #[should_panic(expected = "AccessKit node payload differs from fresh projection")]
    fn consumer_rejects_stale_text_run() {
        omit_payload_change(
            |ui, node| {
                ui.tree.node_mut(node).unwrap().set_text("New").unwrap();
            },
            true,
        );
    }

    fn omit_payload_change(change: impl FnOnce(&mut FretTester, NodeId), text: bool) {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let kind = if text {
            NodeKind::Text("Old".into())
        } else {
            NodeKind::Box
        };
        let node = tree
            .spawn_child(
                root,
                kind,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(60.0);
                    style.height = Length::Px(20.0);
                }),
            )
            .unwrap();
        if !text {
            let semantic = SemanticsNode::new(SemanticsRole::Slider).with(|node| {
                node.label = Some("Original label".into());
                node.value = Some("Original value".into());
            });
            tree.node_mut(node)
                .unwrap()
                .set_semantics(Some(semantic))
                .unwrap();
        }
        let mut ui = FretTester::new(tree, DataStore::new(), root, (120.0, 40.0));
        ui.layout();
        ui.assert_surface_invariants();
        change(&mut ui, node);
        ui.layout();
        omit_accesskit_update(&mut ui, node, text);
    }

    fn omit_accesskit_update(ui: &mut FretTester, target: NodeId, text: bool) {
        let audit = ui.surface_audit.as_mut().unwrap();
        let id = audit.bridge.published_id(target).unwrap();
        let target_id = if text {
            let node = audit
                .consumer
                .as_ref()
                .unwrap()
                .state()
                .node_by_tree_local_id(id, GRAFT)
                .unwrap();
            let run = node
                .children()
                .find(|node| node.role() == Role::TextRun)
                .unwrap();
            run.locate().0
        } else {
            id
        };
        let target = GraftTarget {
            tree_id: GRAFT,
            scale: 1.0,
        };
        let mut delta = audit.bridge.update_with_dt(
            &ui.tree,
            ui.root,
            &mut ui.text,
            target,
            A11yFrame::default(),
        );
        let update = delta
            .iter_mut()
            .find(|update| update.tree_id == GRAFT)
            .unwrap();
        let count = update.nodes.len();
        update.nodes.retain(|(id, _)| *id != target_id);
        assert_eq!(
            update.nodes.len() + 1,
            count,
            "fault must omit a real update for a still-live address"
        );
        audit.apply(delta);
        compare_unmodified_consumer(ui);
    }

    fn compare_unmodified_consumer(ui: &mut FretTester) {
        let mut fresh = Accessibility::default();
        fresh.set_active(true);
        let full = fresh.update(
            &ui.tree,
            ui.root,
            &mut ui.text,
            GraftTarget {
                tree_id: GRAFT,
                scale: 1.0,
            },
        );
        ui.surface_audit.as_ref().unwrap().compare(&fresh, full);
    }

    #[test]
    #[should_panic(expected = "outside its mount root")]
    fn mount_rejects_a_detached_authored_node() {
        let mut ui = FretTester::mount(
            parse_blueprint(
                r#"@fret(1)
export component Main() {
    col() {
        frame(key: "child")
    }
}
"#,
            )
            .unwrap(),
            "Main",
            (40.0, 40.0),
            &[],
        )
        .unwrap();
        let child = ui.tree.find_by_key(ui.root(), "child").unwrap();
        ui.tree.detach_subtree(child).unwrap();
        assert_retained_topology(&ui.tree);
        assert_mount_invariants(&ui.tree, ui.mounted.as_ref().unwrap());
    }
}
