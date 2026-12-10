use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{Action, ActionRequest, NodeId as AccessId, TreeId, TreeUpdate},
};
use fret_core::{NodeId, text::TextLayoutCache};
use fret_test::FretTester;

pub(super) struct LiveAccess {
    bridge: Accessibility,
    consumer: Tree,
    text: TextLayoutCache,
}

impl LiveAccess {
    const TARGET: GraftTarget = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };

    pub(super) fn new(ui: &FretTester) -> Self {
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let mut text = TextLayoutCache::new();
        let [update]: [TreeUpdate; 1] = bridge
            .update(&ui.tree, ui.root(), &mut text, Self::TARGET)
            .try_into()
            .expect("initial AccessKit tree");
        Self {
            bridge,
            consumer: Tree::new(update, true),
            text,
        }
    }

    pub(super) fn replay(&mut self, ui: &FretTester) {
        for update in self
            .bridge
            .update(&ui.tree, ui.root(), &mut self.text, Self::TARGET)
        {
            assert!(update.tree.is_none(), "expected an incremental update");
            self.consumer
                .update_and_process_changes(update, &mut Ignore);
        }
    }

    pub(super) fn by_id(&self, id: AccessId) -> Option<NodeRef<'_>> {
        self.consumer
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
    }

    pub(super) fn focus(&self) -> Option<AccessId> {
        let state = self.consumer.state();
        state
            .focus_id()
            .and_then(|id| state.node_by_id(id))
            .map(|node| node.locate().0)
    }

    #[track_caller]
    pub(super) fn id(&self, node: NodeId) -> AccessId {
        self.bridge.published_id(node).expect("published node")
    }

    #[track_caller]
    pub(super) fn node(&self, node: NodeId) -> NodeRef<'_> {
        self.by_id(self.id(node)).expect("live consumer node")
    }

    pub(super) fn action(&self, ui: &mut FretTester, id: AccessId, action: Action) -> ActionResult {
        self.bridge.action(
            &mut ui.tree,
            ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: None,
            },
        )
    }
}

struct Ignore;

impl TreeChangeHandler for Ignore {
    fn node_added(&mut self, _: &NodeRef<'_>) {}
    fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
}
