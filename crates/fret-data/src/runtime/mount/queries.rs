//! Lexical container dependencies and their retained style subscriptions.

use std::collections::BTreeMap;

use fret_core::{
    NodeId, UiTree,
    layout::{
        ContainerBreakpoint, ContainerComparison, ContainerPredicate, ContainerQueryLayout,
        ContainerQueryRule, ContainerQueryScope, LayoutAxis, Length, ViewportMetrics,
    },
};
use fret_loader::{
    OP_BRANCH_FALSE, OP_CONST_SCALAR, OP_EQ_NE_CMP, OP_LOAD_CONTAINER, OP_LOAD_PSEUDO_STATE,
    OP_LOAD_TOKEN, OP_PHI_MERGE, OP_PURE_ARITH, TAINT_PUBLIC, TY_BOOL_ID, TY_LENGTH_ID,
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{
    BundleError, DataStore, FretBundle, MountedBundle, QUOTA, dirty, mount_error, pools, rom,
    style, tree_error, vm,
};
use crate::runtime::bundle::{ConstantValue, Dag};

#[derive(Default)]
pub(super) struct Queries {
    subscribers: BTreeMap<usize, Subscriber>,
    scopes: BTreeMap<NodeId, Scope>,
    layout_revision: u64,
    needs_refresh: bool,
    staged_extents: SettledExtents,
}

pub(super) type SettledExtents = FxHashMap<u64, [Option<f32>; 2]>;

struct Subscriber {
    hosts: [Option<NodeId>; 2],
    declarations: Vec<Declaration>,
}

struct Declaration {
    property: usize,
    tests: SmallVec<[Test; 2]>,
    conjunction_host: Option<NodeId>,
    projection: Option<Projection>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Projection {
    breakpoint: u8,
    native_layout: bool,
}

struct Subscription {
    node: usize,
    bits: u8,
}

#[derive(Default)]
struct Scope {
    definition: Option<ContainerQueryScope>,
    subscribers: Vec<Subscription>,
    mask: Option<u8>,
    settled: Option<[f32; 2]>,
    exact_readers: Vec<(usize, u8)>,
    geometry_revision: u64,
    needs_refresh: bool,
}

#[derive(Default)]
struct Definition {
    scope: ContainerQueryScope,
    subscriptions: Vec<u8>,
    projections: Vec<(usize, usize, Option<Projection>)>,
}

#[derive(Clone, Copy)]
struct Test {
    axis: usize,
    comparison: ContainerComparison,
    threshold: Threshold,
}

#[derive(Clone, Copy)]
enum Threshold {
    Literal(u64),
    Token { schema: u16, slot: u16 },
}

impl Definition {
    fn register(&mut self, breakpoint: ContainerBreakpoint) -> Result<u8, BundleError> {
        let breakpoints = &mut self.scope.breakpoints;
        if let Some(index) = breakpoints.iter().position(|value| *value == breakpoint) {
            return Ok(index as u8);
        }
        if breakpoints.len() == 8 {
            return Err(QUOTA.into());
        }
        let index = breakpoints.len() as u8;
        breakpoints.push(breakpoint);
        Ok(index)
    }
}

impl Queries {
    pub(super) fn with_settled_extents(extents: SettledExtents) -> Self {
        Self {
            staged_extents: extents,
            ..Self::default()
        }
    }

    pub(super) fn snapshot(&self, nodes: &[super::Retained], tree: &UiTree) -> SettledExtents {
        self.subscribers
            .keys()
            .map(|&index| {
                let identity = nodes[index].identity;
                (identity, self.extents(index, identity, tree))
            })
            .collect()
    }

    pub(super) fn clear_staging_scopes(&mut self) {
        *self = Self::with_settled_extents(std::mem::take(&mut self.staged_extents));
    }

    pub(super) fn clear_staged_extents(&mut self) {
        self.staged_extents = SettledExtents::default();
    }

    pub(super) fn has_subscribers(&self) -> bool {
        !self.subscribers.is_empty()
    }

    pub(super) fn projection(
        &self,
        node: usize,
        property: usize,
        tree: &UiTree,
    ) -> (bool, Option<bool>) {
        let Some(declaration) = self.subscribers.get(&node).and_then(|subscriber| {
            let index = subscriber
                .declarations
                .binary_search_by_key(&property, |declaration| declaration.property)
                .ok()?;
            subscriber.declarations.get(index)
        }) else {
            return (false, None);
        };
        let Some(projection) = declaration.projection else {
            return (false, None);
        };
        let matched = declaration
            .conjunction_host
            .and_then(|host| tree.container_query_matches(host))
            .is_some_and(|mask| mask & (1 << projection.breakpoint) != 0);
        (projection.native_layout, Some(matched))
    }

    pub(super) fn extents(&self, index: usize, identity: u64, tree: &UiTree) -> [Option<f32>; 2] {
        if let Some(&sample) = self.staged_extents.get(&identity) {
            return sample;
        }
        let Some(subscriber) = self.subscribers.get(&index) else {
            return [None; 2];
        };
        std::array::from_fn(|axis| {
            let host = subscriber.hosts[axis]?;
            let bounds = tree.local_bounds(host)?;
            Some([bounds.width, bounds.height][axis])
        })
    }

    pub(super) fn collect_matches(&mut self, tree: &UiTree, dirty: &mut dirty::Invalidation) {
        let revision = tree.settled_layout_revision();
        if self.layout_revision == revision {
            return;
        }
        self.layout_revision = revision;
        for (&host, scope) in &mut self.scopes {
            let geometry = tree.surface_geometry_revision(host);
            if !scope.exact_readers.is_empty()
                && (scope.geometry_revision != geometry || scope.settled.is_none())
            {
                scope.geometry_revision = geometry;
                let next = tree
                    .local_bounds(host)
                    .map(|bounds| [bounds.width, bounds.height]);
                let axes = [0, 1].into_iter().fold(0u8, |bits, axis| {
                    bits | (u8::from(
                        scope.settled.map(|size| size[axis]) != next.map(|size| size[axis]),
                    ) << axis)
                });
                scope.settled = next;
                for &(node, mask) in &scope.exact_readers {
                    if axes & mask != 0 {
                        dirty.mark_node(node);
                    }
                }
            }
            let Some(mask) = tree.container_query_matches(host) else {
                continue;
            };
            let changed = scope.mask.replace(mask).map_or(u8::MAX, |old| old ^ mask);
            for subscriber in &scope.subscribers {
                if subscriber.bits & changed != 0 {
                    dirty.mark_node(subscriber.node);
                }
            }
        }
    }

    pub(super) fn definition_inputs(
        &self,
        mount: &MountedBundle,
        index: usize,
        mut link: impl FnMut(usize, u32),
    ) -> Option<bool> {
        let subscriber = self.subscribers.get(&index)?;
        let node = &mount.nodes[index];
        let mut alignment = false;
        for declaration in &subscriber.declarations {
            let prop = &node.props[declaration.property];
            let name = mount.bundle.string(prop.binding.name).unwrap_or_default();
            let native =
                declaration.conjunction_host.is_some() && style::is_query_layout(name, &node.tag);
            alignment |= native && matches!(name, "align_x" | "align_y");
            if native {
                link(prop.instance, prop.binding.dag);
            }
            if native {
                for guard in &prop.guards {
                    if !style::container_condition(&mount.bundle, guard.dag) {
                        link(guard.instance, guard.dag);
                    }
                }
            }
        }
        if alignment {
            for prop in &node.props {
                if matches!(mount.bundle.string(prop.binding.name), Some("dir" | "axis")) {
                    link(prop.instance, prop.binding.dag);
                    for guard in &prop.guards {
                        if !style::container_condition(&mount.bundle, guard.dag) {
                            link(guard.instance, guard.dag);
                        }
                    }
                }
            }
        }
        Some(subscriber.declarations.iter().any(|declaration| {
            declaration
                .tests
                .iter()
                .any(|test| matches!(test.threshold, Threshold::Token { .. }))
        }))
    }

    pub(super) fn invalidate_definitions(&mut self, index: usize) {
        if let Some(subscriber) = self.subscribers.get(&index) {
            for host in subscriber.hosts.into_iter().flatten() {
                if let Some(scope) = self.scopes.get_mut(&host) {
                    scope.needs_refresh = true;
                    self.needs_refresh = true;
                }
            }
        }
    }

    fn define_scope(
        &self,
        mount: &MountedBundle,
        tree: &mut UiTree,
        store: &DataStore,
        host: NodeId,
        scope: &Scope,
    ) -> Result<Definition, BundleError> {
        let mut next = Definition::default();
        let (view, density) = query_units(mount.environment);
        for subscription in &scope.subscribers {
            let index = subscription.node;
            let node = &mount.nodes[index];
            let subscriber = self.subscribers.get(&index).ok_or(rom::INVALID)?;
            let present = tree.kind(node.node).is_some() && !tree.is_exiting_snapshot(node.node);
            let layouts = if present {
                subscriber.layouts(mount, tree, store, index, density)
            } else {
                SmallVec::new()
            };
            let mut bits = 0;
            for (ordinal, declaration) in subscriber.declarations.iter().enumerate() {
                let prop = &node.props[declaration.property];
                let inputs =
                    style::Inputs::app(mount, store, Some(prop.instance), Some(index), Some(tree));
                let resolve = |test: &Test| {
                    test.resolve(&inputs, view, density)
                        .ok_or_else(invalid_comparison)
                };
                if declaration.conjunction_host == Some(host) {
                    let projection = if present {
                        let [first, tail @ ..] = declaration.tests.as_slice() else {
                            return Err(rom::INVALID.into());
                        };
                        let breakpoint = next.register(ContainerBreakpoint {
                            predicate: resolve(first)?,
                            and: tail.first().map(resolve).transpose()?,
                        })?;
                        let layout = layouts.get(ordinal).copied().unwrap_or_default();
                        let native_layout = layout != ContainerQueryLayout::default();
                        if !native_layout {
                            bits |= 1 << breakpoint;
                        }
                        if native_layout
                            && style::plain_gates_pass(mount, &prop.guards, store, tree, index)
                        {
                            next.scope.rules.push(ContainerQueryRule {
                                breakpoint,
                                target: node.node,
                                priority: u32::try_from(declaration.property).map_err(|_| QUOTA)?,
                                layout,
                            });
                        }
                        Some(Projection {
                            breakpoint,
                            native_layout,
                        })
                    } else {
                        None
                    };
                    next.projections.push((index, ordinal, projection));
                } else if present && declaration.conjunction_host.is_none() {
                    for test in &declaration.tests {
                        if subscriber.hosts[test.axis] == Some(host) {
                            bits |= 1
                                << next.register(ContainerBreakpoint {
                                    predicate: resolve(test)?,
                                    and: None,
                                })?;
                        }
                    }
                }
            }
            next.subscriptions.push(bits);
        }
        Ok(next)
    }
}

impl Subscriber {
    fn layouts(
        &self,
        mount: &MountedBundle,
        tree: &mut UiTree,
        store: &DataStore,
        index: usize,
        density: f32,
    ) -> SmallVec<[ContainerQueryLayout; 4]> {
        let node = &mount.nodes[index];
        let name = |declaration: &Declaration| {
            mount
                .bundle
                .string(node.props[declaration.property].binding.name)
                .unwrap_or_default()
        };
        // The ordinary projection owns partial padding, whose edges cascade independently.
        let partial_padding = node.props.iter().any(|prop| {
            mount
                .bundle
                .string(prop.binding.name)
                .is_some_and(|name| name.starts_with("pad_"))
        });
        let mut base = None;
        let mut normal_axes = 0;
        let mut size_declared = false;
        let mut normal_padding = partial_padding;
        let mut normal_gap = 0u8;
        let mut dynamic_flow_axis = false;
        let mut layouts: SmallVec<[ContainerQueryLayout; 4]> = self
            .declarations
            .iter()
            .map(|declaration| {
                let prop = &node.props[declaration.property];
                let name = name(declaration);
                dynamic_flow_axis |= matches!(name, "dir" | "axis");
                let layout = if declaration.conjunction_host.is_some()
                    && style::is_query_layout(name, &node.tag)
                    && !(partial_padding && matches!(name, "pad" | "padding"))
                    && !mount.caller_styles.contains_key(&index)
                    && prop.binding.taint == TAINT_PUBLIC
                {
                    let base =
                        base.get_or_insert_with(|| tree.style(node.node).unwrap_or_default());
                    let inputs = style::Inputs::app(
                        mount,
                        store,
                        Some(prop.instance),
                        Some(index),
                        Some(tree),
                    );
                    vm::evaluate_with(
                        &mount.bundle,
                        prop.binding.dag,
                        &inputs,
                        tree,
                        |output, _| style::container_layout(base, name, output.value(), density),
                    )
                    .unwrap_or_default()
                } else {
                    ContainerQueryLayout::default()
                };
                size_declared |= name == "size";
                if layout == ContainerQueryLayout::default() {
                    normal_axes |= size_axes(name);
                    normal_padding |= matches!(name, "pad" | "padding");
                    normal_gap |= gap_axes(name);
                }
                layout
            })
            .collect();
        // Overlapping sizes use a single cascade when any declaration needs a node-local calc.
        if normal_axes != 0 {
            let normal_axes = if size_declared { 3 } else { normal_axes };
            for (layout, declaration) in layouts.iter_mut().zip(&self.declarations) {
                if size_axes(name(declaration)) & normal_axes != 0 {
                    *layout = ContainerQueryLayout::default();
                }
            }
        }
        if normal_padding {
            for layout in &mut layouts {
                layout.padding = None;
            }
        }
        if normal_gap != 0 {
            for (layout, declaration) in layouts.iter_mut().zip(&self.declarations) {
                if gap_axes(name(declaration)) & normal_gap != 0 {
                    layout.gap = None;
                    layout.row_gap = None;
                    layout.column_gap = None;
                }
            }
        }
        // When a container query mutates `dir`/`axis` on the same node, axis-dependent
        // alignment must cascade against the final effective flow axis rather than `base`.
        if dynamic_flow_axis {
            for (layout, declaration) in layouts.iter_mut().zip(&self.declarations) {
                if matches!(
                    name(declaration),
                    "align_x" | "align_y" | "align" | "distribute"
                ) {
                    *layout = ContainerQueryLayout::default();
                }
            }
        }
        layouts
    }
}

fn gap_axes(name: &str) -> u8 {
    match name {
        "gap" => 3,
        "gap_x" | "column_gap" => 1,
        "gap_y" | "row_gap" => 2,
        _ => 0,
    }
}

fn size_axes(name: &str) -> u8 {
    match name {
        "w" => 1,
        "h" => 2,
        "size" => 3,
        _ => 0,
    }
}

fn container_axes(bundle: &FretBundle, dag: u32) -> u8 {
    let Some(dag) = bundle.dag(dag) else { return 0 };
    dag.sources()
        .filter(|source| source.opcode == OP_LOAD_CONTAINER && source.a < 2)
        .fold(0, |axes, source| axes | (1 << source.a))
}

impl MountedBundle {
    pub(super) fn install_queries(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        previous: Option<&Self>,
    ) -> Result<(), BundleError> {
        let mut queries = Queries::default();
        let mut branch_axes = FxHashMap::<usize, u8>::default();
        for branch in &self.branches {
            if let Some(parent) = branch.parent {
                let axes = branch
                    .dags(self)
                    .fold(0, |axes, dag| axes | container_axes(&self.bundle, dag));
                if axes != 0 {
                    *branch_axes.entry(parent).or_default() |= axes;
                }
            }
        }
        for (index, node) in self.nodes.iter().enumerate() {
            let mut hosts = [None; 2];
            let mut declarations = Vec::new();
            let mut exact = branch_axes.remove(&index).unwrap_or_default();
            for (property, prop) in node.props.iter().enumerate() {
                exact |= container_axes(&self.bundle, prop.binding.dag);
                let mut tests = SmallVec::<[Test; 2]>::new();
                let mut conjunction = true;
                for guard in &prop.guards {
                    if !style::container_condition(&self.bundle, guard.dag) {
                        continue;
                    }
                    let dag = self.bundle.dag(guard.dag).ok_or(rom::INVALID)?;
                    let simple = read_tests(&self.bundle, dag, &mut tests)?;
                    conjunction &= simple && guard.sense;
                }
                if tests.is_empty() {
                    continue;
                }
                // A nested non-query guard is part of the same flattened condition.
                for guard in &prop.guards {
                    verify_pure(self.bundle.dag(guard.dag).ok_or(rom::INVALID)?)?;
                }
                for test in &tests {
                    if hosts[test.axis].is_none() {
                        hosts[test.axis] =
                            Some(self.lexical_container(index, test.axis, tree, store)?);
                    }
                    if hosts[test.axis] == Some(node.node)
                        && self
                            .bundle
                            .string(prop.binding.name)
                            .is_some_and(outer_layout)
                    {
                        return Err(mount_error(
                            "E304",
                            "self queries cannot change the outer box",
                        ));
                    }
                }
                let host = hosts[tests[0].axis];
                let conjunction_host = if conjunction
                    && tests.len() <= 2
                    && tests.iter().all(|test| hosts[test.axis] == host)
                {
                    host
                } else {
                    None
                };
                declarations.push(Declaration {
                    property,
                    tests,
                    conjunction_host,
                    projection: None,
                });
            }
            if !declarations.is_empty() || exact != 0 {
                for (axis, host) in hosts.iter_mut().enumerate() {
                    let bit = 1 << axis;
                    if exact & bit != 0 {
                        if host.is_none() {
                            *host = Some(self.lexical_container(index, axis, tree, store)?);
                        }
                        if let Some(host) = *host {
                            queries
                                .scopes
                                .entry(host)
                                .or_default()
                                .exact_readers
                                .push((index, bit));
                        }
                    }
                }
                for host in hosts
                    .into_iter()
                    .flatten()
                    .filter(|_| !declarations.is_empty())
                {
                    let scope = queries.scopes.entry(host).or_default();
                    if scope.subscribers.last().is_none_or(|sub| sub.node != index) {
                        scope.subscribers.push(Subscription {
                            node: index,
                            bits: 0,
                        });
                    }
                }
                queries.subscribers.insert(
                    index,
                    Subscriber {
                        hosts,
                        declarations,
                    },
                );
            }
        }
        // Only records from this mount's live registry can keep or clear a core scope.
        let prev_queries = previous.map_or(&self.queries, |previous| &previous.queries);
        queries.layout_revision = prev_queries.layout_revision;
        for (&host, previous) in &prev_queries.scopes {
            if let Some(scope) = queries.scopes.get_mut(&host) {
                scope.definition = previous.definition.clone();
                scope.mask = previous.mask;
                scope.settled = previous.settled;
                scope.geometry_revision = previous.geometry_revision;
            } else if previous.definition.is_some() && tree.kind(host).is_some() {
                tree.set_container_query_scope(host, None)
                    .map_err(tree_error)?;
            }
        }
        self.queries.scopes.clear();
        queries.needs_refresh = !queries.scopes.is_empty();
        for scope in queries.scopes.values_mut() {
            scope.needs_refresh = true;
        }
        queries.staged_extents = std::mem::take(&mut self.queries.staged_extents);
        self.queries = queries;
        self.refresh_query_scopes(tree, store, |_| {})
    }

    pub(super) fn refresh_query_scopes(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mut mark: impl FnMut(usize),
    ) -> Result<(), BundleError> {
        if !self.queries.needs_refresh {
            return Ok(());
        }
        let mut scopes = std::mem::take(&mut self.queries.scopes);
        let result = (|| {
            for (&host, scope) in scopes.iter_mut().filter(|(_, scope)| scope.needs_refresh) {
                if tree.kind(host).is_none() {
                    continue;
                }
                let Definition {
                    scope: definition,
                    subscriptions,
                    projections,
                } = self.queries.define_scope(self, tree, store, host, scope)?;
                if scope.definition.as_ref() != Some(&definition) {
                    tree.set_container_query_scope(host, Some(definition.clone()))
                        .map_err(tree_error)?;
                    scope.definition = Some(definition);
                    scope.mask = None;
                    for subscriber in &scope.subscribers {
                        mark(subscriber.node);
                    }
                }
                for (subscriber, bits) in scope.subscribers.iter_mut().zip(subscriptions) {
                    subscriber.bits = bits;
                }
                for (index, ordinal, projection) in projections {
                    if let Some(declaration) = self
                        .queries
                        .subscribers
                        .get_mut(&index)
                        .and_then(|subscriber| subscriber.declarations.get_mut(ordinal))
                        && declaration.projection != projection
                    {
                        declaration.projection = projection;
                        mark(index);
                    }
                }
                scope.needs_refresh = false;
            }
            Ok(())
        })();
        self.queries.scopes = scopes;
        self.queries.needs_refresh = result.is_err();
        result
    }

    fn lexical_container(
        &self,
        index: usize,
        axis: usize,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<NodeId, BundleError> {
        let owner = self.instances[self.nodes[index].instance].state_scope;
        let mut parent = Some(index);
        while let Some(index) = parent {
            let node = &self.nodes[index];
            if self.instances[node.instance].state_scope != owner {
                break;
            }
            if let Some(prop) = node
                .props
                .iter()
                .rev()
                .find(|prop| self.bundle.string(prop.binding.name) == Some("@container:axis"))
            {
                let inputs =
                    style::Inputs::app(self, store, Some(prop.instance), Some(index), Some(tree));
                let covers = vm::evaluate_with(
                    &self.bundle,
                    prop.binding.dag,
                    &inputs,
                    tree,
                    |output, _| {
                        let value = output.value();
                        style::variant(value, "both")
                            || style::variant(value, ["inline", "block"][axis])
                    },
                );
                if covers == Ok(true) {
                    return Ok(node.node);
                }
            }
            if node.features.has(dirty::Features::PORTAL) {
                break;
            }
            parent = node.parent;
        }
        Err(missing_scope())
    }
}

fn missing_scope() -> BundleError {
    mount_error(
        "E306",
        "container predicate has no compatible lexical scope",
    )
}

fn invalid_comparison() -> BundleError {
    mount_error(
        "E304",
        "container predicate requires a static border-box threshold",
    )
}

fn outer_layout(name: &str) -> bool {
    matches!(
        name,
        "w" | "h"
            | "size"
            | "display"
            | "visible"
            | "aspect_ratio"
            | "anchor"
            | "offset_x"
            | "offset_y"
            | "margin"
            | "inset"
            | "grid_col"
            | "grid_row"
            | "col_span"
            | "row_span"
            | "self_align"
            | "self_cross_align"
            | "self_align_x"
            | "self_align_y"
    ) || name.starts_with("margin_")
        || name.starts_with("inset_")
}

fn verify_pure(dag: Dag<'_>) -> Result<(), BundleError> {
    let impure = dag.taint != TAINT_PUBLIC
        || dag
            .ops
            .as_chunks::<8>()
            .0
            .iter()
            .any(|op| op[0] == OP_LOAD_PSEUDO_STATE && operand(op, 0) != 1 << 6);
    if impure {
        return Err(mount_error(
            "E308",
            "container queries require public, non-interactive guards",
        ));
    }
    Ok(())
}

fn operand(op: &[u8; 8], index: usize) -> u16 {
    let start = 2 + 2 * index;
    u16::from_le_bytes([op[start], op[start + 1]])
}

fn constant_bits(bundle: &FretBundle, dag: Dag<'_>, op: &[u8; 8]) -> Option<u64> {
    let ConstantValue::Bits(bits) = bundle
        .constant(dag.const_base.checked_add(u32::from(operand(op, 0)))?)?
        .value
    else {
        return None;
    };
    Some(bits)
}

fn read_tests(
    bundle: &FretBundle,
    dag: Dag<'_>,
    tests: &mut SmallVec<[Test; 2]>,
) -> Result<bool, BundleError> {
    let ops = dag.ops.as_chunks::<8>().0;
    let mut direct = SmallVec::<[usize; 2]>::new();
    let mut used = [false; fret_loader::MAX_DAG_LEN];
    for (index, op) in ops.iter().enumerate() {
        let opcode = op[0];
        if !matches!(opcode, OP_EQ_NE_CMP | OP_PURE_ARITH) {
            continue;
        }
        let a = usize::from(operand(op, 0));
        let b = usize::from(operand(op, 1));
        let Some((left, right)) = ops.get(a).zip(ops.get(b)) else {
            continue;
        };
        let (axis_reg, threshold_reg, reversed) = match (left[0], right[0]) {
            (OP_LOAD_CONTAINER, _) => (a, b, false),
            (_, OP_LOAD_CONTAINER) => (b, a, true),
            _ => continue,
        };
        let mode = operand(op, 2);
        use ContainerComparison as C;
        let comparison = match (opcode, mode, reversed) {
            (OP_EQ_NE_CMP, 0 | 1, _) => C::Equal,
            (OP_PURE_ARITH, 7, false) | (OP_PURE_ARITH, 9, true) => C::Less,
            (OP_PURE_ARITH, 8, false) | (OP_PURE_ARITH, 10, true) => C::AtMost,
            (OP_PURE_ARITH, 9, false) | (OP_PURE_ARITH, 7, true) => C::Greater,
            (OP_PURE_ARITH, 10, false) | (OP_PURE_ARITH, 8, true) => C::AtLeast,
            _ => continue,
        };
        let threshold_op = &ops[threshold_reg];
        if dag.reg_types.get(threshold_reg) != Some(&TY_LENGTH_ID) {
            return Err(invalid_comparison());
        }
        let threshold = match threshold_op[0] {
            OP_CONST_SCALAR => Threshold::Literal(
                constant_bits(bundle, dag, threshold_op).ok_or_else(invalid_comparison)?,
            ),
            OP_LOAD_TOKEN if operand(threshold_op, 0) >= 2 => Threshold::Token {
                schema: operand(threshold_op, 0),
                slot: operand(threshold_op, 1),
            },
            _ => return Err(invalid_comparison()),
        };
        let axis = usize::from(operand(&ops[axis_reg], 0));
        used[axis_reg] = true;
        tests.push(Test {
            axis,
            comparison,
            threshold,
        });
        if opcode != OP_EQ_NE_CMP || mode == 0 {
            direct.push(index);
        }
    }
    if ops
        .iter()
        .zip(used)
        .any(|(op, used)| op[0] == OP_LOAD_CONTAINER && !used)
    {
        return Err(invalid_comparison());
    }
    // A native core rule can express a comparison or two comparisons joined
    // by a short-circuit AND. Other pure conditions use the normal style VM.
    let [first, tail @ ..] = direct.as_slice() else {
        return Ok(false);
    };
    let last = ops.len() - 1;
    Ok(match tail {
        [] => *first == last,
        [second] => {
            let merge = &ops[last];
            let branch = usize::from(operand(merge, 2));
            let no = usize::from(operand(merge, 1));
            merge[0] == OP_PHI_MERGE
                && usize::from(operand(merge, 0)) == *second
                && ops.get(branch).is_some_and(|op| {
                    op[0] == OP_BRANCH_FALSE && usize::from(operand(op, 0)) == *first
                })
                && dag.reg_types.get(no) == Some(&TY_BOOL_ID)
                && ops.get(no).is_some_and(|op| {
                    op[0] == OP_CONST_SCALAR && constant_bits(bundle, dag, op) == Some(0)
                })
        }
        _ => false,
    })
}

pub(super) fn query_units(
    environment: Option<crate::SurfaceEnvironment>,
) -> (ViewportMetrics, f32) {
    environment.map_or((ViewportMetrics::new([0.0; 2]), 1.0), |env| {
        (env.viewport, env.scale)
    })
}

impl Test {
    fn resolve(
        self,
        input: &style::Inputs<'_>,
        view: ViewportMetrics,
        density: f32,
    ) -> Option<ContainerPredicate> {
        let bits = match self.threshold {
            Threshold::Literal(bits) => bits,
            Threshold::Token { schema, slot } => input.token(schema, slot)?.0.bits(),
        };
        let [w, h] = view.size;
        let threshold = match pools::length(bits, density)? {
            Length::Px(n) => n,
            Length::Rem(n) => n * view.root_font_size,
            Length::Vw(n) => n / 100.0 * w,
            Length::Vh(n) => n / 100.0 * h,
            Length::Vmin(n) => n / 100.0 * w.min(h),
            Length::Vmax(n) => n / 100.0 * w.max(h),
            _ => return None,
        };
        (threshold.is_finite() && threshold >= 0.0).then_some(ContainerPredicate {
            axis: [LayoutAxis::X, LayoutAxis::Y][self.axis],
            comparison: self.comparison,
            threshold,
        })
    }
}
