//! Preorder breakpoint evaluation against definite container border boxes.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use slotmap::SparseSecondaryMap;

use crate::tree::release_column;
use crate::{DirtyFlags, NodeId, TreeError, UiTree};

use super::solve::{LayoutFlags, LayoutNodes};
use super::{
    AlignItems, AxisSizing, Display, DisplayMode, EdgeInsets, FlexWrap, JustifyContent,
    JustifyItems, LayoutAxis, Length,
};

/// Comparison against a container border-box dimension in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContainerComparison {
    /// Match below the threshold.
    Less,
    /// Match at or below the threshold.
    AtMost,
    /// Match above the threshold.
    Greater,
    /// Match at or above the threshold.
    AtLeast,
    /// Match exactly at the threshold.
    Equal,
}

/// One axis predicate. Thresholds are resolved before registering the scope.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainerPredicate {
    /// Container axis to compare.
    pub axis: LayoutAxis,
    /// Comparison to apply to that extent.
    pub comparison: ContainerComparison,
    /// Finite, non-negative border-box threshold.
    pub threshold: f32,
}

impl ContainerPredicate {
    fn matches(self, [width, height]: [Option<f32>; 2]) -> Option<bool> {
        let actual = match self.axis {
            LayoutAxis::X => width,
            LayoutAxis::Y => height,
        };
        actual.map(|value| match self.comparison {
            ContainerComparison::Less => value < self.threshold,
            ContainerComparison::AtMost => value <= self.threshold,
            ContainerComparison::Greater => value > self.threshold,
            ContainerComparison::AtLeast => value >= self.threshold,
            ContainerComparison::Equal => value == self.threshold,
        })
    }
}

/// A breakpoint with an optional second predicate that must also match.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainerBreakpoint {
    /// First predicate of the breakpoint.
    pub predicate: ContainerPredicate,
    /// Second predicate, useful for combined inline and block constraints.
    pub and: Option<ContainerPredicate>,
}

macro_rules! query_layout {
    ($($field:ident: $ty:ty => $doc:literal),+ $(,)?) => {
        /// Layout values contributed by a matching breakpoint. Empty slots use the resting style.
        #[derive(Debug, Default, Clone, Copy, PartialEq)]
        pub struct ContainerQueryLayout {
            $(#[doc = $doc] pub $field: Option<$ty>,)+
        }

        #[derive(Default)]
        struct LayoutPriorities {
            $($field: u32,)+
        }

        impl ContainerQueryLayout {
            fn overlay(&mut self, rule: &ContainerQueryRule, priorities: &mut LayoutPriorities) {
                $(if let Some(value) = rule.layout.$field
                    && (self.$field.is_none() || rule.priority > priorities.$field)
                {
                    self.$field = Some(value);
                    priorities.$field = rule.priority;
                })+
            }
        }
    };
}

query_layout! {
    w: AxisSizing => "Preferred inline sizing slot of a descendant.",
    h: AxisSizing => "Preferred block sizing slot of a descendant.",
    display: DisplayMode => "Visibility of a descendant. `Contents` is fixed at mount time.",
    flow_axis: LayoutAxis => "Main axis of a flow container.",
    wrap: FlexWrap => "Flex line wrapping policy.",
    gap: Length => "Fallback gap for both axes.",
    column_gap: Length => "Gap between columns.",
    row_gap: Length => "Gap between rows.",
    padding: EdgeInsets => "Logical padding of the container.",
    align_items: AlignItems => "Cross-axis or block-axis child alignment.",
    justify_items: JustifyItems => "Inline-axis grid child alignment.",
    justify_content: JustifyContent => "Distribution along the flex main or grid inline axis.",
}

/// A layout update on a scope host or a lexical descendant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainerQueryRule {
    /// Zero-based index into the scope's breakpoint list.
    pub breakpoint: u8,
    /// Node to update when the breakpoint matches.
    pub target: NodeId,
    /// Source declaration order. Higher values win independently for each slot.
    pub priority: u32,
    /// Layout values to apply.
    pub layout: ContainerQueryLayout,
}

/// Breakpoints and layout subscriptions owned by one `@container` host.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ContainerQueryScope {
    /// Up to eight breakpoints.
    pub breakpoints: Vec<ContainerBreakpoint>,
    /// For equal priority, the nearest host wins, then the later rule within that host.
    pub rules: Vec<ContainerQueryRule>,
}

#[derive(Debug, Clone)]
struct Scope {
    definition: ContainerQueryScope,
    active: Option<u8>,
}

#[derive(Debug, Default, Clone)]
pub(super) struct ContainerQueries {
    scopes: SparseSecondaryMap<NodeId, Scope>,
    values: SparseSecondaryMap<NodeId, ContainerQueryLayout>,
    presentation: Vec<NodeId>,
    pub(super) updates: Vec<NodeId>,
}

impl ContainerQueries {
    pub(super) fn release_heap_columns(
        self,
        record: &mut dyn FnMut(&'static str, &mut dyn FnMut()),
    ) {
        release_column(record, "layout.queries.scopes", self.scopes);
        release_column(record, "layout.queries.values", self.values);
        release_column(record, "layout.queries.presentation", self.presentation);
        release_column(record, "layout.queries.updates", self.updates);
    }

    pub(super) fn is_host(&self, node: NodeId) -> bool {
        self.scopes.contains_key(node)
    }

    pub(super) fn has_scopes(&self) -> bool {
        !self.scopes.is_empty()
    }

    pub(super) fn value(&self, node: NodeId) -> ContainerQueryLayout {
        self.values.get(node).copied().unwrap_or_default()
    }

    pub(super) fn clear_scope(&mut self, host: NodeId) -> Option<ContainerQueryScope> {
        self.scopes.remove(host).map(|scope| scope.definition)
    }

    pub(super) fn remove(&mut self, node: NodeId) {
        self.scopes.remove(node);
        self.values.remove(node);
    }

    fn active_value(&self, nodes: &LayoutNodes, node: NodeId) -> ContainerQueryLayout {
        let mut layout = ContainerQueryLayout::default();
        let mut priorities = LayoutPriorities::default();
        for host in std::iter::successors(Some(node), |&id| nodes.get(id)?.parent) {
            if let Some(scope) = self.scopes.get(host)
                && let Some(mask) = scope.active
            {
                for rule in scope.definition.rules.iter().rev() {
                    if rule.target == node && mask & (1 << rule.breakpoint) != 0 {
                        layout.overlay(rule, &mut priorities);
                    }
                }
            }
        }
        layout
    }

    fn set_value(&mut self, node: NodeId, value: ContainerQueryLayout) -> bool {
        let old = self.value(node);
        if old == value {
            return false;
        }
        if value == ContainerQueryLayout::default() {
            self.values.remove(node);
        } else {
            self.values.insert(node, value);
        }
        if old.display != value.display {
            self.queue_presentation(node);
        }
        true
    }

    pub(super) fn refresh(&mut self, nodes: &LayoutNodes, node: NodeId) -> bool {
        self.set_value(node, self.active_value(nodes, node))
    }

    pub(super) fn evaluate(&mut self, host: NodeId, size: [Option<f32>; 2], nodes: &LayoutNodes) {
        let Some(scope) = self.scopes.get_mut(host) else {
            return;
        };
        let mut mask = 0;
        let mut evaluated = false;
        for (index, breakpoint) in scope.definition.breakpoints.iter().enumerate() {
            let first = breakpoint.predicate.matches(size);
            let second = breakpoint
                .and
                .map_or(Some(true), |predicate| predicate.matches(size));
            let matches = match (first, second) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
            let bit = 1 << index;
            evaluated |= matches.is_some();
            // Intrinsic probes can precede the assigned size of a fractional axis.
            if matches.unwrap_or_else(|| scope.active.is_some_and(|mask| mask & bit != 0)) {
                mask |= bit;
            }
        }
        if !evaluated && !scope.definition.breakpoints.is_empty()
            || scope.active.replace(mask) == Some(mask)
        {
            return;
        }
        let len = scope.definition.rules.len();
        let mut previous = None;
        for index in 0..len {
            let target = self.scopes[host].definition.rules[index].target;
            if previous.replace(target) == Some(target)
                || !std::iter::successors(Some(target), |&node| nodes.get(node)?.parent)
                    .take_while(|&node| {
                        nodes
                            .get(node)
                            .is_some_and(|entry| !entry.flags.contains(LayoutFlags::EXITING))
                    })
                    .any(|node| node == host)
            {
                continue;
            }
            if self.refresh(nodes, target) {
                self.updates.push(target);
            }
        }
    }

    pub(super) fn take_presentation(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.presentation)
    }

    pub(super) fn queue_presentation(&mut self, node: NodeId) {
        if !self.presentation.contains(&node) {
            self.presentation.push(node);
        }
    }

    pub(super) fn return_presentation(&mut self, scratch: Vec<NodeId>) {
        self.presentation = scratch;
    }
}

impl UiTree {
    /// Replaces a container's breakpoint registration. Rule targets must be in its lexical
    /// subtree and share its layout root. Self queries can only change child arrangement.
    pub fn set_container_query_scope(
        &mut self,
        host: NodeId,
        scope: Option<ContainerQueryScope>,
    ) -> Result<(), TreeError> {
        self.kind(host).ok_or(TreeError::MissingNode)?;
        let scope = if let Some(mut scope) = scope {
            if self.styles.flags[host].display() == Display::Contents
                || scope.breakpoints.len() > 8
                || !scope
                    .breakpoints
                    .iter()
                    .flat_map(|bp| [Some(bp.predicate), bp.and])
                    .flatten()
                    .all(|predicate| predicate.threshold.is_finite() && predicate.threshold >= 0.0)
            {
                return Err(TreeError::InvalidContainerQuery);
            }
            for rule in &mut scope.rules {
                let target = rule.target;
                let layout = &mut rule.layout;
                self.kind(target).ok_or(TreeError::MissingNode)?;
                if usize::from(rule.breakpoint) >= scope.breakpoints.len()
                    || layout.display == Some(DisplayMode::Contents)
                    || layout.display.is_some()
                        && self.styles.flags[target].display() == Display::Contents
                    || target == host
                        && (layout.w.is_some() || layout.h.is_some() || layout.display.is_some())
                    || !self.is_within(target, host)
                    || self.layout.root_of(target) != self.layout.root_of(host)
                {
                    return Err(TreeError::InvalidContainerQuery);
                }
                layout.w = layout.w.map(super::node::sanitize);
                layout.h = layout.h.map(super::node::sanitize);
            }
            // Mount-time sorting retains author order for updates on the same subscriber.
            let preorder_key = |target| {
                let mut path = Vec::new();
                let mut node = target;
                while node != host {
                    let Some(parent) = self.parent(node) else {
                        break;
                    };
                    path.push(
                        self.children(parent)
                            .iter()
                            .position(|&id| id == node)
                            .unwrap_or_default(),
                    );
                    node = parent;
                }
                path.reverse();
                path
            };
            scope
                .rules
                .sort_by_cached_key(|rule| preorder_key(rule.target));
            Some(scope)
        } else {
            None
        };
        let previous = self.layout.queries.clear_scope(host);
        if previous.is_none() && scope.is_none() {
            return Ok(());
        }
        if let Some(previous) = previous {
            for rule in previous.rules {
                if self.kind(rule.target).is_some()
                    && self.layout.queries.refresh(&self.layout.nodes, rule.target)
                {
                    self.mark_dirty(rule.target, DirtyFlags::STYLE | DirtyFlags::LAYOUT);
                }
            }
        }
        if let Some(definition) = scope {
            self.layout.queries.scopes.insert(
                host,
                Scope {
                    definition,
                    active: None,
                },
            );
        }
        self.mark_dirty(host, DirtyFlags::LAYOUT);
        Ok(())
    }

    /// Returns the last evaluated breakpoint mask. Bit zero corresponds to the first breakpoint.
    pub fn container_query_matches(&self, host: NodeId) -> Option<u8> {
        self.layout.queries.scopes.get(host)?.active
    }
}
