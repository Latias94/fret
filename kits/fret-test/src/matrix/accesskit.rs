use std::collections::HashMap;

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler, TreeState};
use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{ActionRequest, Live, Node, NodeId as AccessId, Role, TreeId, TreeUpdate},
};
use fret_core::{
    NodeId, UiTree,
    semantics::{A11yAnnouncementCursor, LiveAnnouncement, LiveRegion},
};

use super::{StepError, catch_contract};
use crate::FretTester;

const WINDOW: TreeId = TreeId::ROOT;

#[derive(Debug)]
pub(super) struct LiveAccessKit {
    bridge: Accessibility,
    consumer: Option<Tree>,
    announcements: Option<(NodeId, A11yAnnouncementCursor)>,
}

impl LiveAccessKit {
    pub(super) fn new() -> Self {
        Self {
            bridge: active_bridge(),
            consumer: None,
            announcements: None,
        }
    }

    pub(super) fn consumer(&self) -> Option<&Tree> {
        self.consumer.as_ref()
    }

    pub(super) fn node(&self, node: NodeId) -> Option<NodeRef<'_>> {
        self.consumer()?
            .state()
            .node_by_tree_local_id(self.address(node)?, WINDOW)
    }

    pub(super) fn address(&self, node: NodeId) -> Option<AccessId> {
        self.bridge.published_id(node)
    }

    pub(super) fn action(&self, tree: &mut UiTree, request: ActionRequest) -> ActionResult {
        self.bridge.action(tree, request)
    }

    pub(super) fn publish(&mut self, ui: &mut FretTester, parity: bool) -> Result<(), StepError> {
        let root = ui.root();
        let target = GraftTarget {
            tree_id: WINDOW,
            scale: f64::from(ui.scale_factor()),
        };
        let focused = ui.tree.window_has_focus(root);
        if parity
            && self
                .announcements
                .as_ref()
                .is_none_or(|(surface, _)| *surface != root)
        {
            self.announcements = Some((root, ui.tree.subscribe_a11y_announcements(root)));
        }
        catch_contract(|| {
            let mut handler = IgnoreChanges;
            for update in self.bridge.update(&ui.tree, root, &mut ui.text, target) {
                if let Some(consumer) = &mut self.consumer {
                    consumer.update_and_process_changes(update, &mut handler);
                } else {
                    self.consumer = Some(Tree::new(update, focused));
                }
            }
            let consumer = self
                .consumer
                .as_mut()
                .ok_or_else(|| StepError::contract("initial publication is missing"))?;
            if consumer.state().is_host_focused() != focused {
                consumer.update_host_focus_state_and_process_changes(focused, &mut handler);
            }
            Ok(())
        })
        .map_err(|error| failure(error.to_string()))?;
        if parity {
            let mut fresh = active_bridge();
            let fresh_updates = fresh.update(&ui.tree, root, &mut ui.text, target);
            let [mut full]: [TreeUpdate; 1] = fresh_updates
                .try_into()
                .map_err(|_| failure("expected one full window projection"))?;
            // A new bridge subscribes at the current position. Replay this frame's transient
            // messages from a separate cursor so they are covered by the full comparison.
            if let Some((_, cursor)) = &mut self.announcements {
                append_announcements(&mut full, cursor.pull(&ui.tree))?;
            }
            let reference = catch_contract(|| Ok(Tree::new(full, focused)))
                .map_err(|error| failure(error.to_string()))?;
            compare(
                self.consumer.as_ref().unwrap().state(),
                &self.bridge,
                reference.state(),
                &fresh,
            )?;
        }
        Ok(())
    }
}

fn active_bridge() -> Accessibility {
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    bridge
}

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef<'_>) {}
    fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
}

fn append_announcements(
    update: &mut TreeUpdate,
    messages: Vec<LiveAnnouncement>,
) -> Result<(), StepError> {
    if messages.is_empty() {
        return Ok(());
    }
    let root_id = update
        .tree
        .as_ref()
        .ok_or_else(|| failure("missing full tree metadata"))?
        .root;
    let mut id = update.nodes.iter().map(|(id, _)| id.0).max().unwrap_or(0);
    let mut nodes = Vec::with_capacity(messages.len());
    for message in messages {
        let (role, live) = match message.priority {
            LiveRegion::Polite => (Role::Status, Live::Polite),
            LiveRegion::Assertive => (Role::Alert, Live::Assertive),
        };
        let mut node = Node::new(role);
        node.set_live(live);
        node.set_live_atomic();
        node.set_label(message.text.replace('\u{fffc}', ""));
        id += 1;
        nodes.push((AccessId(id), node));
    }
    let (_, root) = update
        .nodes
        .iter_mut()
        .find(|(id, _)| *id == root_id)
        .ok_or_else(|| failure("missing full tree root"))?;
    for (id, _) in &nodes {
        root.push_child(*id);
    }
    update.nodes.extend(nodes);
    Ok(())
}

fn compare(
    incremental: &TreeState,
    live: &Accessibility,
    reference: &TreeState,
    fresh: &Accessibility,
) -> Result<(), StepError> {
    let mut ids = HashMap::new();
    let mut pairs = Vec::new();
    let mut pending = vec![(incremental.root(), reference.root())];
    while let Some((current, expected)) = pending.pop() {
        let (current_id, expected_id) = (local_id(&current)?, local_id(&expected)?);
        let owner = live.published_node(WINDOW, current_id);
        let expected_owner = fresh.published_node(WINDOW, expected_id);
        if owner != expected_owner || (owner.is_none() && current.role() != expected.role()) {
            return Err(failure(format!(
                "tree order differs at {current_id:?} ({owner:?}, {:?}); expected {expected_id:?} ({expected_owner:?}, {:?})",
                current.role(),
                expected.role()
            )));
        }
        if let Some(target) = current.data().active_descendant()
            && (target == current_id || incremental.node_by_tree_local_id(target, WINDOW).is_none())
        {
            return Err(failure(format!(
                "dangling or self-referential active_descendant {target:?} on {current_id:?}"
            )));
        }
        if ids.insert(expected_id, current_id).is_some() {
            return Err(failure(format!(
                "duplicate node {expected_id:?} in full tree"
            )));
        }
        if current.data().children().len() != expected.data().children().len() {
            return Err(failure(format!(
                "child count differs for {current_id:?} ({owner:?}, {:?}): {} vs {}",
                current.role(),
                current.data().children().len(),
                expected.data().children().len()
            )));
        }
        pending.extend(current.children().zip(expected.children()));
        pairs.push((current, expected));
    }

    // Address allocation is independent in the two bridges. Rebase IDs in the fresh
    // projection before comparing every node property, including text runs and relations.
    for (current, expected) in pairs {
        let expected = remap_ids(expected.data().clone(), &ids)?;
        if *current.data() != expected {
            return Err(failure(format!(
                "node {:?} ({:?}) differs from full projection\n  incremental: {:?}\n  full: {expected:?}",
                local_id(&current)?,
                current.role(),
                current.data()
            )));
        }
    }
    let reference_focus = reference.focus().as_ref().map(local_id).transpose()?;
    let actual_focus = incremental.focus().as_ref().map(local_id).transpose()?;
    if local_id(&incremental.focus_in_tree())? != ids[&local_id(&reference.focus_in_tree())?]
        || actual_focus != reference_focus.map(|id| ids[&id])
    {
        return Err(failure("incremental focus differs from full projection"));
    }
    Ok(())
}

fn local_id(node: &NodeRef<'_>) -> Result<AccessId, StepError> {
    node.tree_state
        .locate_node(node.id())
        .map(|(id, _)| id)
        .ok_or_else(|| failure("consumer node is missing its local address"))
}

fn remap_ids(mut node: Node, ids: &HashMap<AccessId, AccessId>) -> Result<Node, StepError> {
    let rebase = |id| {
        ids.get(&id)
            .copied()
            .ok_or_else(|| failure(format!("full projection refers to missing node {id:?}")))
    };
    macro_rules! rebase_list {
        ($($get:ident => $set:ident),* $(,)?) => {$({
            let ids = node.$get();
            if !ids.is_empty() {
                node.$set(ids.iter().copied().map(rebase).collect::<Result<Vec<_>, _>>()?);
            }
        })*};
    }
    macro_rules! rebase_relation {
        ($($get:ident => $set:ident),* $(,)?) => {$({
            if let Some(id) = node.$get() {
                node.$set(rebase(id)?);
            }
        })*};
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
        selection.anchor.node = rebase(selection.anchor.node)?;
        selection.focus.node = rebase(selection.focus.node)?;
        node.set_text_selection(selection);
    }
    Ok(node)
}

fn failure(detail: impl Into<String>) -> StepError {
    StepError::oracle("AccessKit parity", detail)
}
