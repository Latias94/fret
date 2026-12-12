use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    iter::successors,
};

use fret_core::{
    NodeId, PseudoState,
    observe::{SnapshotNode, UiSnapshot},
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_render::Rect;

/// Selects nodes from a redacted public semantic snapshot.
#[derive(Debug)]
pub enum Finder<'a> {
    /// A live node resolved through a mounted component or controller contract.
    Id(NodeId),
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
            Self::Id(id) => node.id == *id,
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

/// Checks structure, focus, relationships, test IDs, numeric ranges, and redaction in a public snapshot.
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
    let excluded = F::HIDDEN | F::DEBUG_OVERLAY | F::AGENT_HIDDEN;
    let mut test_ids = HashMap::new();
    for node in &snapshot.nodes {
        let mut issue = |message: &str| errors.push(format!("{:?} {message}", node.id));
        let sem = &node.semantics;
        let secret = sem.flags.contains(F::SECRET);
        let Rect {
            x,
            y,
            width,
            height,
        } = node.bounds;
        if ![x, y, width, height].into_iter().all(f32::is_finite) || width < 0.0 || height < 0.0 {
            issue("has invalid bounds");
        }
        if sem.flags.intersects(excluded) {
            issue("is excluded from public semantics");
        }
        let allowed_disabled = if sem.flags.contains(F::FOCUSABLE) {
            A::FOCUS
        } else {
            A::empty()
        };
        if sem.flags.contains(F::DISABLED) && !sem.actions.difference(allowed_disabled).is_empty() {
            issue("is disabled and exposes actions");
        }
        if secret
            && (node.key.is_some()
                || sem.label.is_some()
                || sem.value.is_some()
                || sem.description.is_some()
                || sem.test_id.is_some()
                || sem.numeric.is_some()
                || sem.active_descendant.is_some()
                || !sem.controls.is_empty()
                || !sem.owns.is_empty()
                || sem.placeholder.is_some()
                || sem
                    .actions
                    .intersects(A::EDIT_TEXT | A::SET_VALUE | A::INCREMENT | A::DECREMENT))
        {
            issue("exposes unredacted SECRET semantics");
        }
        if let Some(test_id) = sem.test_id.as_deref().filter(|_| !secret) {
            match test_ids.entry(test_id) {
                Entry::Vacant(entry) => {
                    entry.insert(node.id);
                }
                Entry::Occupied(first) => issue(&format!(
                    "duplicates test_id {test_id:?} from {:?}",
                    first.get()
                )),
            }
        }
        if let Some(numeric) = sem.numeric
            && (![numeric.min, numeric.max, numeric.value, numeric.step]
                .into_iter()
                .all(f64::is_finite)
                || !(numeric.min..=numeric.max).contains(&numeric.value)
                || numeric.step < 0.0)
        {
            issue(
                "has invalid SemanticsNumeric (expected finite values, min <= value <= max, and step >= 0)",
            );
        }
        let primary_focused = snapshot.focused == Some(node.id);
        let any_focused = node.state.contains(PseudoState::FOCUSED);
        if (primary_focused && !any_focused)
            || ((primary_focused || any_focused)
                && (!sem.flags.contains(F::FOCUSABLE) || !sem.actions.contains(A::FOCUS)))
        {
            issue("has inconsistent focus semantics");
        }
        let target = |id| {
            nodes.get(&id).copied().filter(|target| {
                id != node.id && !target.semantics.flags.intersects(excluded | F::SECRET)
            })
        };
        let label = sem.labelled_by.and_then(target);
        if sem.labelled_by.is_some() && label.is_none() {
            issue("has an invalid labelled_by target");
        }
        if let Some(id) = sem.described_by
            && target(id).is_none()
        {
            issue(&format!("has an invalid described_by target {id:?}"));
        }
        if let Some(id) = sem.active_descendant
            && !target(id).is_some_and(|target| !target.semantics.flags.contains(F::DISABLED))
        {
            issue(&format!("has an invalid active_descendant target {id:?}"));
        }
        for (name, links) in [("controls", &sem.controls), ("owns", &sem.owns)] {
            let mut seen = HashSet::new();
            for &id in links {
                if target(id).is_none() {
                    issue(&format!("has an invalid {name} target {id:?}"));
                } else if !seen.insert(id) {
                    issue(&format!("has a duplicate {name} target {id:?}"));
                }
            }
        }
        let named_action = A::ACTIVATE
            | A::EDIT_TEXT
            | A::SET_VALUE
            | A::INCREMENT
            | A::DECREMENT
            | A::EXPAND
            | A::COLLAPSE;
        if sem.actions.intersects(named_action)
            && !secret
            && !labelled(node)
            && !label.is_some_and(labelled)
        {
            issue(&format!(
                "has actions that need an accessible label ({:?}, key {:?}, actions {:?})",
                sem.role,
                node.key,
                sem.actions & named_action,
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Rendered evidence for a numeric progress or meter control.
#[cfg(feature = "surface-audit")]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VisualRange {
    Determinate {
        fill_fraction: f64,
        /// A displayed whole percentage, if the control renders one.
        displayed_percent: Option<f64>,
    },
    Indeterminate,
}

/// Compares an AccessKit range with the rendered fill and optional percentage.
///
/// Use `fill_tolerance` to account for pixel quantization of a measured fraction.
/// Percentages allow half a percentage point of rounding. Indeterminate paint
/// requires that AccessKit omit the current numeric value.
#[cfg(feature = "surface-audit")]
pub fn check_range_ratio_parity(
    node: &fret_a11y::accesskit::Node,
    visual: VisualRange,
    fill_tolerance: f64,
) -> Result<(), String> {
    let VisualRange::Determinate {
        fill_fraction,
        displayed_percent,
    } = visual
    else {
        return match node.numeric_value() {
            None => Ok(()),
            Some(value) => Err(format!(
                "indeterminate control exposes AccessKit valuenow {value}"
            )),
        };
    };
    let (Some(min), Some(max), Some(value)) = (
        node.min_numeric_value(),
        node.max_numeric_value(),
        node.numeric_value(),
    ) else {
        return Err("determinate control is missing its AccessKit bounds or value".into());
    };
    let extent = max - min;
    if !extent.is_finite() || extent <= 0.0 || !(min..=max).contains(&value) {
        return Err(format!(
            "invalid AccessKit range {min}..={max} with value {value}"
        ));
    }
    let expected = (value - min) / extent;
    if !(0.0..=1.0).contains(&fill_tolerance) {
        return Err(format!("invalid rendered fill tolerance {fill_tolerance}"));
    }
    if !(0.0..=1.0).contains(&fill_fraction) || (expected - fill_fraction).abs() > fill_tolerance {
        return Err(format!(
            "AccessKit fraction {expected} differs from rendered fill {fill_fraction}"
        ));
    }
    if let Some(percent) = displayed_percent
        && (!(0.0..=100.0).contains(&percent) || (expected * 100.0 - percent).abs() > 0.5)
    {
        return Err(format!(
            "AccessKit percentage {} differs from displayed {percent}%",
            expected * 100.0
        ));
    }
    Ok(())
}

#[cfg(all(test, feature = "surface-audit"))]
mod range_tests {
    use fret_a11y::accesskit::{Node, Role};

    use super::{VisualRange, check_range_ratio_parity};

    fn range(min: f64, max: f64, value: f64) -> Node {
        let mut node = Node::new(Role::ProgressIndicator);
        node.set_min_numeric_value(min);
        node.set_max_numeric_value(max);
        node.set_numeric_value(value);
        node
    }

    #[test]
    fn a_semantic_fifty_of_fifty_must_not_render_half_full() {
        let visual = VisualRange::Determinate {
            fill_fraction: 0.5,
            displayed_percent: Some(50.0),
        };
        assert!(
            check_range_ratio_parity(&range(0.0, 50.0, 50.0), visual, 0.0)
                .unwrap_err()
                .contains("fraction 1")
        );
        check_range_ratio_parity(&range(0.0, 100.0, 50.0), visual, 0.0).unwrap();
    }

    #[test]
    fn range_normalizes_from_min_and_checks_the_displayed_percentage() {
        let node = range(20.0, 80.0, 40.0);
        let visual = |percent| VisualRange::Determinate {
            fill_fraction: 0.333,
            displayed_percent: Some(percent),
        };
        check_range_ratio_parity(&node, visual(33.0), 0.001).unwrap();
        assert!(
            check_range_ratio_parity(&node, visual(50.0), 0.001)
                .unwrap_err()
                .contains("displayed 50%")
        );
        assert!(check_range_ratio_parity(&range(40.0, 40.0, 40.0), visual(0.0), 0.001).is_err());
    }

    #[test]
    fn indeterminate_progress_has_no_valuenow() {
        let mut node = range(0.0, 100.0, 0.0);
        assert!(check_range_ratio_parity(&node, VisualRange::Indeterminate, 0.0).is_err());
        node.clear_numeric_value();
        check_range_ratio_parity(&node, VisualRange::Indeterminate, 0.0).unwrap();
        let determinate = VisualRange::Determinate {
            fill_fraction: 0.0,
            displayed_percent: None,
        };
        assert!(check_range_ratio_parity(&node, determinate, 0.0).is_err());
    }
}
