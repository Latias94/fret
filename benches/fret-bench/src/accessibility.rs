use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

#[derive(Default)]
pub struct Consumer {
    pub tree: Option<Tree>,
    pub updates: usize,
    pub peak_nodes: usize,
}

impl std::fmt::Debug for Consumer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Consumer")
            .field("active", &self.tree.is_some())
            .field("updates", &self.updates)
            .field("peak_nodes", &self.peak_nodes)
            .finish()
    }
}

impl Consumer {
    pub fn apply(&mut self, update: accesskit::TreeUpdate) {
        self.updates += 1;
        self.peak_nodes = self.peak_nodes.max(update.nodes.len());
        if let Some(tree) = &mut self.tree {
            tree.update_and_process_changes(update, &mut IgnoreChanges);
        } else {
            self.tree = Some(Tree::new(update, true));
        }
    }
}
