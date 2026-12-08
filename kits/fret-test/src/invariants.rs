use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{NodeId as AccessId, TreeId, Uuid},
};
use fret_core::{
    NodeEligibility, NodeId, OccupantId, SeatId, UiTree, behaviors::Interaction,
    semantics::SemanticsFlags, text::TextLayoutCache,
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
        }
    }
}

impl FretTester {
    /// Audits retained topology and references, then replays the current surface's AccessKit
    /// publication into a persistent consumer. Call after each operation's settled frame.
    pub fn assert_surface_invariants(&mut self) {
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
        audit.replay(tree, self.root, &mut self.text, self.scale_factor);
    }

    #[cfg(any(feature = "stateful", all(test, feature = "surface-audit")))]
    pub(crate) fn dispatch_surface_audit_accesskit_action(
        &mut self,
        target: NodeId,
        action: fret_a11y::accesskit::Action,
        data: Option<fret_a11y::accesskit::ActionData>,
    ) -> Option<bool> {
        let audit = self.surface_audit.as_ref()?;
        let target_node = audit.bridge.published_id(target)?;
        let consumer = audit.consumer.as_ref()?;
        consumer.state().node_by_tree_local_id(target_node, GRAFT)?;
        let result = audit.bridge.action(
            &mut self.tree,
            fret_a11y::accesskit::ActionRequest {
                action,
                target_tree: GRAFT,
                target_node,
                data,
            },
        );
        let handled = match result {
            fret_a11y::ActionResult::Widget(request) => self.run_semantic_action(request),
            fret_a11y::ActionResult::Handled | fret_a11y::ActionResult::TextEdited(_) => true,
            _ => false,
        };
        Some(handled)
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
    for (surface, capture) in tree.pointer_captures() {
        live(tree, surface, "capture surface");
        live(tree, capture.target, "pointer capture");
        assert!(captured.insert(capture.id), "duplicate pointer capture");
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

impl SurfaceAudit {
    fn replay(&mut self, tree: &UiTree, root: NodeId, text: &mut TextLayoutCache, scale: f32) {
        let target = GraftTarget {
            tree_id: GRAFT,
            scale: f64::from(scale),
        };
        for update in self.bridge.update(tree, root, text, target) {
            if let Some(consumer) = &mut self.consumer {
                consumer.update_and_process_changes(update, &mut IgnoreChanges);
            } else {
                self.consumer = Some(Tree::new(update, true));
            }
            assert_consumer(self.consumer.as_ref().unwrap());
        }
        let consumer = self
            .consumer
            .as_ref()
            .expect("initial AccessKit publication");
        assert_consumer_focus(
            consumer,
            expected_focus(tree, root, text, target.scale, &self.bridge),
        );
        let state = consumer.state();
        assert!(
            state.subtree_root(GRAFT).is_some(),
            "surface subtree was not published"
        );
        let mut pending = vec![state.root()];
        while let Some(node) = pending.pop() {
            let (id, tree_id) = state.locate_node(node.id()).unwrap();
            if tree_id == GRAFT && (1..1 << 63).contains(&id.0) {
                assert_projected_descendant(tree, &self.bridge, node, id, tree_id);
            }
            for child in node.children() {
                pending.push(child);
            }
        }
    }
}

fn assert_projected_descendant(
    tree: &UiTree,
    bridge: &Accessibility,
    owner: NodeRef<'_>,
    id: AccessId,
    graft: TreeId,
) {
    let source = bridge
        .published_node(graft, id)
        .unwrap_or_else(|| panic!("stale projected node {id:?}"));
    live(tree, source, "retained semantic owner");
    assert_eq!(bridge.published_id(source), Some(id));
    let expected = tree
        .semantic_node(source)
        .and_then(|node| node.active_descendant)
        .and_then(|target| {
            live(tree, target, "retained active_descendant");
            let flags = tree.semantic_flags(target);
            let id = bridge.published_id(target)?;
            (target != source
                && NodeEligibility::semantics_allow_interaction(flags)
                && !flags.contains(SemanticsFlags::SECRET)
                && owner.tree_state.node_by_tree_local_id(id, graft).is_some())
            .then_some(id)
        });
    assert_eq!(
        owner.data().active_descendant(),
        expected,
        "AccessKit active_descendant differs from the current occupant"
    );
}

fn expected_focus(
    tree: &UiTree,
    root: NodeId,
    text: &mut TextLayoutCache,
    scale: f64,
    bridge: &Accessibility,
) -> (TreeId, AccessId, AccessId) {
    if !tree.window_has_focus(root) {
        return (TreeId::ROOT, ROOT_ACCESS_ID, ROOT_ACCESS_ID);
    }
    if tree.focused().is_none() || tree.focus_surface(SeatId::PRIMARY) != Some(root) {
        return (GRAFT, ROOT_ACCESS_ID, ROOT_ACCESS_ID);
    }
    // A fresh projection of Fret's current focus and semantics applies the same visibility,
    // disabled-ancestor and modal rules without reading the incremental bridge or consumer.
    let mut reference = Accessibility::default();
    reference.set_active(true);
    let snapshot = reference
        .update(
            tree,
            root,
            text,
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale,
            },
        )
        .pop()
        .expect("fresh AccessKit projection");
    let focus = snapshot.focus;
    let resolved = snapshot
        .nodes
        .iter()
        .find(|(id, _)| *id == focus)
        .expect("focus in the fresh projection")
        .1
        .active_descendant()
        .unwrap_or(focus);
    let consumer_id = |id| {
        if id == ROOT_ACCESS_ID {
            return id;
        }
        let node = reference
            .published_node(TreeId::ROOT, id)
            .expect("retained node in the fresh projection");
        bridge
            .published_id(node)
            .expect("node in the consumer projection")
    };
    (GRAFT, consumer_id(focus), consumer_id(resolved))
}

fn assert_consumer_focus(
    consumer: &Tree,
    (tree_id, focus, resolved): (TreeId, AccessId, AccessId),
) {
    let state = consumer.state();
    assert_eq!(
        state.locate_node(state.focus_id_in_tree()),
        Some((focus, tree_id)),
        "AccessKit keyboard focus differs from Fret's focus",
    );
    assert_eq!(
        state.focus().and_then(|node| state.locate_node(node.id())),
        Some((resolved, tree_id)),
        "AccessKit resolved focus differs from Fret's focus",
    );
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
    use fret_a11y::accesskit::{Node, Role, TreeInfo, TreeUpdate};
    use fret_core::{
        NodeKind, NodeStyle,
        semantics::{SemanticsNode, SemanticsRole},
    };
    use fret_data::DataStore;
    use fret_data::parse_blueprint;

    use super::*;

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
    #[should_panic(expected = "AccessKit active_descendant differs from the current occupant")]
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
        let audit = ui.surface_audit.as_ref().unwrap();
        let consumer = audit.consumer.as_ref().unwrap();
        assert_consumer(consumer);
        let id = audit.bridge.published_id(owner).unwrap();
        let projected = consumer.state().node_by_tree_local_id(id, GRAFT).unwrap();
        assert_projected_descendant(&ui.tree, &audit.bridge, projected, id, GRAFT);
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
    #[should_panic(expected = "AccessKit keyboard focus differs from Fret's focus")]
    fn consumer_rejects_stale_but_live_focus_after_an_omitted_update() {
        let mut ui = FretTester::mount(
            parse_blueprint("@fret(1)\n\ntemplate Main {\n    box {\n        text_input { key: \"old\" }\n        text_input { key: \"new\" }\n    }\n}\n")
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
        let audit = ui.surface_audit.as_ref().unwrap();
        let expected = expected_focus(&ui.tree, root, &mut ui.text, 1.0, &audit.bridge);
        let new_id = audit.bridge.published_id(new).unwrap();
        assert_eq!(expected, (GRAFT, new_id, new_id));
        let consumer = audit.consumer.as_ref().unwrap();
        assert_consumer(consumer);
        assert_consumer_focus(consumer, expected);
    }

    #[test]
    #[should_panic(expected = "outside its mount root")]
    fn mount_rejects_a_detached_authored_node() {
        let mut ui = FretTester::mount(
            parse_blueprint(
                "@fret(1)\n\ntemplate Main {\n    box {\n        box { key: \"child\" }\n    }\n}\n",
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
