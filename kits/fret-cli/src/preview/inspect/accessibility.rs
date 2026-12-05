use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{Action, Node, NodeId as AccessId, Role, TreeId, TreeUpdate},
};
use fret_core::{NodeId, UiTree, semantics::SemanticsFlags, text::TextLayoutCache};
use fret_data::{DataStore, patch::MountedBlueprint};
use fret_tooling::oracle::OracleFinding;
use serde::Serialize;

use super::{NodeLocation, Phase, PreviewReport, Status};

#[derive(Debug, PartialEq, Serialize)]
pub(in crate::preview) struct SemanticNode {
    role: String,
    name: Option<String>,
    value: Option<String>,
    description: Option<String>,
    placeholder: Option<String>,
    test_id: Option<String>,
    labelled_by: Vec<String>,
    described_by: Vec<String>,
    controls: Vec<String>,
    owns: Vec<String>,
    active_descendant: Option<String>,
    error_message: Option<String>,
    actions: Vec<String>,
    disabled: bool,
    read_only: bool,
    focused: bool,
    selected: Option<bool>,
    expanded: Option<bool>,
    toggled: Option<String>,
    numeric: Option<Numeric>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Numeric {
    value: f64,
    min: Option<f64>,
    max: Option<f64>,
    step: Option<f64>,
}

const ACTIONS: &[Action] = &[
    Action::Click,
    Action::Focus,
    Action::Blur,
    Action::ReplaceSelectedText,
    Action::SetTextSelection,
    Action::SetValue,
    Action::Increment,
    Action::Decrement,
    Action::Expand,
    Action::Collapse,
    Action::ScrollIntoView,
    Action::SetScrollOffset,
    Action::ScrollUp,
    Action::ScrollDown,
    Action::ScrollLeft,
    Action::ScrollRight,
    Action::ShowContextMenu,
    Action::ShowTooltip,
    Action::HideTooltip,
];
const NAMED_ACTIONS: &[Action] = &[
    Action::Click,
    Action::ReplaceSelectedText,
    Action::SetValue,
    Action::Increment,
    Action::Decrement,
    Action::Expand,
    Action::Collapse,
];

pub(in crate::preview) struct NameBindings<'a> {
    pub(in crate::preview) store: &'a DataStore,
    pub(in crate::preview) mounted: &'a MountedBlueprint,
    pub(in crate::preview) missing: &'a BTreeSet<&'a str>,
}

impl NameBindings<'_> {
    fn missing_for(&self, id: NodeId, role: Role) -> Option<&str> {
        if self.missing.is_empty() {
            return None;
        }
        let properties: &[_] = if role == Role::Label {
            &["aria-label", "value"]
        } else {
            &["aria-label", "label"]
        };
        let mut pending: Vec<_> = properties
            .iter()
            .filter_map(|prop| self.mounted.read_binding(id, prop))
            .flat_map(|binding| binding.dependencies())
            .collect();
        let mut seen = HashSet::new();
        while let Some(path) = pending.pop() {
            if !seen.insert(path) {
                continue;
            }
            if let Some(name) = self.store.resolve_path(path)
                && self.missing.contains(name)
            {
                return Some(name);
            }
            if let Some(info) = self.store.inspect_path(path) {
                pending.extend(info.dependencies);
            }
        }
        None
    }
}

pub(in crate::preview) fn collect_accessibility(
    report: &mut PreviewReport,
    tree: &UiTree,
    root: NodeId,
    text: &mut TextLayoutCache,
    locations: &HashMap<NodeId, NodeLocation>,
    bindings: NameBindings<'_>,
) {
    let mut accessibility = Accessibility::default();
    accessibility.set_active(true);
    let updates = accessibility.update(
        tree,
        root,
        text,
        GraftTarget {
            tree_id: TreeId::ROOT,
            scale: f64::from(report.fixture.scale),
        },
    );
    let location = |id: AccessId| {
        tree.node_for_semantics_id(id.0)
            .and_then(|id| locations.get(&id))
    };
    let [update] = updates.as_slice() else {
        fail(
            report,
            tree,
            "accesskit_tree",
            "expected one initial window tree",
            None,
        );
        return;
    };
    let Some(info) = &update.tree else {
        fail(
            report,
            tree,
            "accesskit_tree",
            "initial window tree has no root",
            None,
        );
        return;
    };
    report.phases.semantics = Status::Passed;
    let nodes: BTreeMap<_, _> = update.nodes.iter().map(|(id, node)| (*id, node)).collect();
    validate_topology(report, tree, update, info.root, &nodes, location);
    let path = |id| location(id).map(|node| node.path.as_str());
    let paths = |ids: &[AccessId]| {
        ids.iter()
            .copied()
            .filter_map(path)
            .map(str::to_owned)
            .collect()
    };
    let mut test_ids = HashSet::new();
    for (&id, &node) in &nodes {
        let Some((retained, at)) = tree
            .node_for_semantics_id(id.0)
            .and_then(|node| Some((node, locations.get(&node)?)))
        else {
            continue;
        };
        let secret = tree
            .semantic_flags(retained)
            .contains(SemanticsFlags::SECRET);
        let mut missing = None;
        let name = if secret {
            None
        } else {
            accessible_name(id, node, &nodes, location, |source, role| {
                if missing.is_none()
                    && let Some(source) = tree.node_for_semantics_id(source.0)
                    && !tree.semantic_flags(source).contains(SemanticsFlags::SECRET)
                {
                    missing = bindings.missing_for(source, role);
                }
            })
        };
        if !secret
            && name.is_none()
            && (NAMED_ACTIONS
                .iter()
                .any(|&action| node.supports_action(action))
                || matches!(
                    node.role(),
                    Role::Button
                        | Role::TextInput
                        | Role::MultilineTextInput
                        | Role::Link
                        | Role::CheckBox
                        | Role::ComboBox
                        | Role::Slider
                        | Role::SpinButton
                        | Role::Switch
                        | Role::RadioButton
                ))
        {
            if let Some(path) = missing {
                report.limit(
                    &[Phase::Semantics],
                    "missing_accessible_name",
                    path,
                    Some(at.clone()),
                );
            } else {
                fail(
                    report,
                    tree,
                    "missing_accessible_name",
                    format!("{:?} needs an accessible name", node.role()),
                    Some((retained, at)),
                );
            }
        }
        let mut issue =
            |kind, message: String| fail(report, tree, kind, message, Some((retained, at)));
        if secret
            && (node.label().is_some()
                || node.value().is_some()
                || node.author_id().is_some()
                || node.description().is_some()
                || node.placeholder().is_some())
        {
            issue(
                "unredacted_semantics",
                "the accessibility projection exposes private content".into(),
            );
        }
        if let Some(test_id) = node.author_id().filter(|_| !secret)
            && !test_ids.insert(test_id)
        {
            issue(
                "duplicate_test_id",
                format!("test ID {test_id:?} is used more than once"),
            );
        }
        let numeric = node
            .numeric_value()
            .filter(|_| !secret)
            .map(|value| Numeric {
                value,
                min: node.min_numeric_value(),
                max: node.max_numeric_value(),
                step: node.numeric_value_step(),
            });
        if let Some(numeric) = &numeric
            && (!numeric.value.is_finite()
                || numeric
                    .min
                    .is_some_and(|min| !min.is_finite() || min > numeric.value)
                || numeric
                    .max
                    .is_some_and(|max| !max.is_finite() || max < numeric.value)
                || numeric
                    .step
                    .is_some_and(|step| !step.is_finite() || step < 0.0))
        {
            issue(
                "invalid_numeric_range",
                "range value or step is outside its bounds".into(),
            );
        }
        for (property, links) in [
            ("labelled-by", node.labelled_by()),
            ("described-by", node.described_by()),
            ("aria-errormessage", node.error_message().as_slice()),
            ("controls", node.controls()),
            ("owns", node.owns()),
            ("active-descendant", node.active_descendant().as_slice()),
        ] {
            if links
                .iter()
                .any(|target| *target == id || !nodes.contains_key(target))
            {
                issue(
                    "invalid_relation",
                    format!("{property} points outside the projected tree or to itself"),
                );
            }
        }
        let public = |value: Option<&str>| value.filter(|_| !secret).map(str::to_owned);
        report.semantics.insert(
            at.path.clone(),
            SemanticNode {
                role: format!("{:?}", node.role()),
                name,
                value: public(node.value().filter(|_| node.role() != Role::Label)),
                description: public(node.description()),
                placeholder: public(node.placeholder()),
                test_id: public(node.author_id()),
                labelled_by: paths(node.labelled_by()),
                described_by: paths(node.described_by()),
                controls: paths(node.controls()),
                owns: paths(node.owns()),
                active_descendant: node.active_descendant().and_then(path).map(str::to_owned),
                error_message: node.error_message().and_then(path).map(str::to_owned),
                actions: ACTIONS
                    .iter()
                    .filter(|&&action| node.supports_action(action))
                    .map(|action| format!("{action:?}"))
                    .collect(),
                disabled: node.is_disabled(),
                read_only: node.is_read_only(),
                focused: id == update.focus,
                selected: node.is_selected(),
                expanded: node.is_expanded(),
                toggled: node.toggled().map(|value| format!("{value:?}")),
                numeric,
            },
        );
    }
}

fn fail(
    report: &mut PreviewReport,
    tree: &UiTree,
    rule: &'static str,
    message: impl Into<String>,
    at: Option<(NodeId, &NodeLocation)>,
) {
    let message = message.into();
    let finding =
        OracleFinding::accessibility_failure(rule, &message, tree, at.map(|(node, _)| node));
    report.fail_oracle(
        Phase::Semantics,
        rule,
        message,
        at.map(|(_, at)| at.clone()),
        finding,
    );
}

fn validate_topology<'a>(
    report: &mut PreviewReport,
    tree: &UiTree,
    update: &TreeUpdate,
    root: AccessId,
    nodes: &BTreeMap<AccessId, &Node>,
    location: impl Fn(AccessId) -> Option<&'a NodeLocation>,
) {
    let mut issue = |kind, message: &str, id: AccessId| {
        let at = tree.node_for_semantics_id(id.0).zip(location(id));
        fail(report, tree, kind, message, at);
    };
    if nodes.len() != update.nodes.len() {
        issue(
            "accesskit_tree",
            "the accessibility update publishes a duplicate node ID",
            root,
        );
    }
    let mut visited = HashSet::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            issue(
                "accesskit_tree",
                "an accessibility node has multiple parents or forms a cycle",
                id,
            );
        } else if let Some(node) = nodes.get(&id) {
            pending.extend(node.children().iter().rev().copied());
        } else {
            issue(
                "accesskit_tree",
                "the accessibility tree references a missing child",
                id,
            );
        }
    }
    if let Some(id) = nodes.keys().find(|id| !visited.contains(*id)) {
        issue(
            "accesskit_tree",
            "an accessibility node is disconnected from the root",
            *id,
        );
    }
    if !visited.contains(&update.focus) || !nodes.contains_key(&update.focus) {
        issue(
            "accesskit_focus",
            "the accessibility focus is missing from the tree",
            update.focus,
        );
    }
}

fn accessible_name<'a>(
    id: AccessId,
    node: &Node,
    nodes: &BTreeMap<AccessId, &Node>,
    location: impl Fn(AccessId) -> Option<&'a NodeLocation>,
    mut empty: impl FnMut(AccessId, Role),
) -> Option<String> {
    let linked = names_from(node.labelled_by(), nodes, &location, &mut empty);
    if linked.is_some() {
        return linked;
    }
    if let Some(name) = direct_name(node) {
        return Some(name.to_owned());
    }
    empty(id, node.role());
    if matches!(
        node.role(),
        Role::Button
            | Role::Link
            | Role::CheckBox
            | Role::ListBoxOption
            | Role::Tab
            | Role::TreeItem
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::RadioButton
            | Role::Switch
    ) {
        return names_from(node.children(), nodes, location, empty);
    }
    None
}

fn direct_name(node: &Node) -> Option<&str> {
    let text = if node.role() == Role::Label {
        node.value()
    } else {
        node.label()
    };
    text.filter(|name| !name.trim().is_empty())
}

fn names_from<'a>(
    ids: &[AccessId],
    nodes: &BTreeMap<AccessId, &Node>,
    location: impl Fn(AccessId) -> Option<&'a NodeLocation>,
    mut empty: impl FnMut(AccessId, Role),
) -> Option<String> {
    let mut names = Vec::new();
    let mut visited = HashSet::new();
    let mut pending: Vec<_> = ids.iter().rev().copied().collect();
    while let Some(id) = pending.pop() {
        if visited.insert(id)
            && let Some(node) = nodes.get(&id)
        {
            if location(id).is_some() {
                if let Some(name) = direct_name(node) {
                    names.push(name);
                    continue;
                }
                empty(id, node.role());
            }
            pending.extend(node.children().iter().rev().copied());
        }
    }
    (!names.is_empty()).then(|| names.join(" "))
}
