use std::{collections::HashMap, iter::successors};

use fret_core::{
    NodeId, PseudoState,
    observe::{SnapshotNode, UiSnapshot},
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_render::Rect;

/// Selects nodes from a redacted public semantic snapshot.
#[derive(Debug)]
pub enum Finder<'a> {
    Key(&'a str),
    TestId(&'a str),
    Label(&'a str),
    Role(SemanticsRole),
    And(Box<Self>, Box<Self>),
    Within(Box<Self>, Box<Self>),
}

impl Finder<'_> {
    pub fn and(self, other: Self) -> Self {
        Self::And(Box::new(self), Box::new(other))
    }

    /// Restricts matches to strict descendants of nodes matching `ancestor`.
    pub fn within(self, ancestor: Self) -> Self {
        Self::Within(Box::new(self), Box::new(ancestor))
    }

    pub fn find(&self, snapshot: &UiSnapshot) -> Vec<NodeId> {
        let nodes = snapshot.nodes.iter().map(|node| (node.id, node)).collect();
        snapshot
            .nodes
            .iter()
            .filter(|node| self.matches(node, &nodes))
            .map(|node| node.id)
            .collect()
    }

    fn matches(&self, node: &SnapshotNode, nodes: &HashMap<NodeId, &SnapshotNode>) -> bool {
        match self {
            Self::Key(key) => node.key.as_deref() == Some(*key),
            Self::TestId(id) => node.semantics.test_id.as_deref() == Some(*id),
            Self::Label(label) => node.semantics.label.as_deref() == Some(*label),
            Self::Role(role) => node.semantics.role == *role,
            Self::And(a, b) => a.matches(node, nodes) && b.matches(node, nodes),
            Self::Within(matching, ancestor) => {
                let parent = |id| nodes.get(&id).copied();
                matching.matches(node, nodes)
                    && successors(node.parent.and_then(parent), |node| {
                        node.parent.and_then(parent)
                    })
                    .take(nodes.len())
                    .any(|node| ancestor.matches(node, nodes))
            }
        }
    }
}

/// Checks structure, focus, action targets and secret redaction in a public semantic snapshot.
pub fn check_a11y_invariants(snapshot: &UiSnapshot) -> Result<(), Vec<String>> {
    use {SemanticsActions as A, SemanticsFlags as F};
    let mut errors = Vec::new();
    let mut nodes = HashMap::with_capacity(snapshot.nodes.len());
    for node in &snapshot.nodes {
        if node.parent.is_some_and(|id| !nodes.contains_key(&id)) {
            errors.push(format!(
                "{:?} must follow its parent in the snapshot",
                node.id
            ));
        }
        if nodes.insert(node.id, node).is_some() {
            errors.push(format!("{:?} occurs twice in the snapshot", node.id));
        }
    }
    if snapshot.focused.is_some_and(|id| !nodes.contains_key(&id)) {
        errors.push(format!("focused node {:?} is missing", snapshot.focused));
    }

    let labelled = |node: &SnapshotNode| {
        node.semantics
            .label
            .as_deref()
            .is_some_and(|label| !label.trim().is_empty())
    };
    for node in &snapshot.nodes {
        let mut issue = |message| errors.push(format!("{:?} {message}", node.id));
        let sem = &node.semantics;
        let Rect {
            x,
            y,
            width,
            height,
        } = node.bounds;
        if ![x, y, width, height].into_iter().all(f32::is_finite) || width < 0.0 || height < 0.0 {
            issue("has invalid bounds");
        }
        if sem
            .flags
            .intersects(F::HIDDEN | F::DEBUG_OVERLAY | F::AGENT_HIDDEN)
        {
            issue("is excluded from public semantics");
        }
        if sem.flags.contains(F::DISABLED) && !sem.actions.is_empty() {
            issue("is disabled and exposes actions");
        }
        if sem.flags.contains(F::SECRET)
            && (node.key.is_some()
                || sem.label.is_some()
                || sem.value.is_some()
                || sem.description.is_some()
                || sem.test_id.is_some()
                || sem.numeric.is_some()
                || sem.labelled_by.is_some()
                || sem
                    .actions
                    .intersects(A::EDIT_TEXT | A::SET_VALUE | A::INCREMENT | A::DECREMENT))
        {
            issue("exposes unredacted SECRET semantics");
        }
        let focused = snapshot.focused == Some(node.id);
        if focused != node.state.contains(PseudoState::FOCUSED)
            || (focused && (!sem.flags.contains(F::FOCUSABLE) || !sem.actions.contains(A::FOCUS)))
        {
            issue("has inconsistent focus semantics");
        }
        let label = sem.labelled_by.and_then(|id| {
            nodes
                .get(&id)
                .copied()
                .filter(|target| id != node.id && !target.semantics.flags.contains(F::SECRET))
        });
        if sem.labelled_by.is_some() && label.is_none() {
            issue("has an invalid labelled_by target");
        }
        let named_action = A::ACTIVATE
            | A::EDIT_TEXT
            | A::SET_VALUE
            | A::INCREMENT
            | A::DECREMENT
            | A::EXPAND
            | A::COLLAPSE;
        if sem.actions.intersects(named_action)
            && !sem.flags.contains(F::SECRET)
            && !labelled(node)
            && !label.is_some_and(labelled)
        {
            issue("has actions that need an accessible label");
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}
