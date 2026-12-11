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
    native_layout: BTreeMap<usize, Vec<usize>>,
    layout_revision: u64,
    needs_refresh: bool,
}

struct Subscriber {
    hosts: [Option<NodeId>; 2],
    declarations: Vec<Declaration>,
}

struct Declaration {
    property: usize,
    tests: SmallVec<[Test; 2]>,
    conjunction_host: Option<NodeId>,
}

#[derive(Default)]
struct Scope {
    definition: ContainerQueryScope,
    subscribers: Vec<usize>,
    mask: Option<u8>,
    settled: Option<[f32; 2]>,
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

impl Scope {
    fn register(
        &mut self,
        subscriber: usize,
        breakpoint: ContainerBreakpoint,
    ) -> Result<u8, BundleError> {
        if self.subscribers.last() != Some(&subscriber) {
            self.subscribers.push(subscriber);
        }
        let breakpoints = &mut self.definition.breakpoints;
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
    pub(super) fn uses_native_layout(&self, node: usize, property: usize) -> bool {
        self.native_layout
            .get(&node)
            .is_some_and(|properties| properties.binary_search(&property).is_ok())
    }

    pub(super) fn extents(&self, index: usize, tree: &UiTree) -> [Option<f32>; 2] {
        let Some(subscriber) = self.subscribers.get(&index) else {
            return [None; 2];
        };
        std::array::from_fn(|axis| {
            let host = subscriber.hosts[axis]?;
            self.scopes
                .get(&host)?
                .settled
                .map(|size| size[axis])
                .or_else(|| {
                    tree.container_query_matches(host)?;
                    let bounds = tree.local_bounds(host)?;
                    [bounds.width, bounds.height].get(axis).copied()
                })
        })
    }

    pub(super) fn collect_matches(&mut self, tree: &UiTree, dirty: &mut dirty::Invalidation) {
        let revision = tree.settled_layout_revision();
        if self.layout_revision == revision {
            return;
        }
        self.layout_revision = revision;
        for (&host, scope) in &mut self.scopes {
            let Some(mask) = tree.container_query_matches(host) else {
                continue;
            };
            scope.settled = tree
                .local_bounds(host)
                .map(|bounds| [bounds.width, bounds.height]);
            if scope.mask.replace(mask) != Some(mask) {
                for &index in &scope.subscribers {
                    dirty.mark_node(index);
                }
            }
        }
    }

    pub(super) fn note_projection(&mut self, index: usize) {
        self.needs_refresh |= self.subscribers.contains_key(&index);
    }

    fn definitions(
        &self,
        mount: &MountedBundle,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<Definitions, BundleError> {
        let mut definitions = Definitions::default();
        let (view, density) = query_units(mount);
        for (&index, subscriber) in &self.subscribers {
            let node = &mount.nodes[index];
            if tree.kind(node.node).is_none() || tree.is_exiting_snapshot(node.node) {
                continue;
            }
            // The ordinary projection owns partial padding, whose edges can cascade
            // independently. Core's padding slot is a complete EdgeInsets value.
            let partial_padding = subscriber.declarations.iter().any(|declaration| {
                mount
                    .bundle
                    .string(node.props[declaration.property].binding.name)
                    .is_some_and(|name| name.starts_with("pad_"))
            });
            let mut resting = None;
            for declaration in &subscriber.declarations {
                let prop = &node.props[declaration.property];
                let inputs =
                    style::Inputs::app(mount, store, Some(prop.instance), Some(index), Some(tree));
                let predicates = declaration
                    .tests
                    .iter()
                    .map(|test| test.resolve(&inputs, view, density))
                    .collect::<Option<SmallVec<[_; 2]>>>()
                    .ok_or_else(invalid_comparison)?;
                if let Some(host) = declaration.conjunction_host {
                    let [first, second @ ..] = predicates.as_slice() else {
                        return Err(rom::INVALID.into());
                    };
                    let scope = definitions.scopes.entry(host).or_default();
                    let breakpoint = scope.register(
                        index,
                        ContainerBreakpoint {
                            predicate: *first,
                            and: second.first().copied(),
                        },
                    )?;
                    let name = mount.bundle.string(prop.binding.name).ok_or(rom::INVALID)?;
                    if (partial_padding && matches!(name, "pad" | "padding"))
                        || mount.caller_styles.contains_key(&index)
                        || prop.binding.taint != TAINT_PUBLIC
                    {
                        continue;
                    }
                    let style =
                        resting.get_or_insert_with(|| tree.style(node.node).unwrap_or_default());
                    let Ok(layout) = vm::evaluate_with(
                        &mount.bundle,
                        prop.binding.dag,
                        &inputs,
                        tree,
                        |output, _| {
                            style::container_layout(
                                style,
                                name,
                                output.value(),
                                density,
                                view.root_font_size,
                            )
                        },
                    ) else {
                        continue;
                    };
                    if layout != ContainerQueryLayout::default() {
                        definitions
                            .native_layout
                            .entry(index)
                            .or_default()
                            .push(declaration.property);
                        if style::plain_gates_pass(mount, &prop.guards, store, tree, index) {
                            scope.definition.rules.push(ContainerQueryRule {
                                breakpoint,
                                target: node.node,
                                layout,
                            });
                        }
                    }
                    // Restore the base for the next independent declaration.
                    resting = None;
                } else {
                    for (test, predicate) in declaration.tests.iter().zip(predicates) {
                        let host = subscriber.hosts[test.axis].ok_or_else(missing_scope)?;
                        if tree.kind(host).is_some() {
                            definitions.scopes.entry(host).or_default().register(
                                index,
                                ContainerBreakpoint {
                                    predicate,
                                    and: None,
                                },
                            )?;
                        }
                    }
                }
            }
        }
        Ok(definitions)
    }
}

#[derive(Default)]
struct Definitions {
    scopes: BTreeMap<NodeId, Scope>,
    native_layout: BTreeMap<usize, Vec<usize>>,
}

impl MountedBundle {
    pub(super) fn install_queries(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        let mut subscribers = BTreeMap::new();
        for (index, node) in self.nodes.iter().enumerate() {
            let mut hosts = [None; 2];
            let mut declarations = Vec::new();
            for (property, prop) in node.props.iter().enumerate() {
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
                });
            }
            if !declarations.is_empty() {
                subscribers.insert(
                    index,
                    Subscriber {
                        hosts,
                        declarations,
                    },
                );
            }
        }
        self.queries.subscribers = subscribers;
        self.queries.needs_refresh = true;
        self.refresh_query_scopes(tree, store, |_| {})
    }

    pub(super) fn clear_query_scopes(&mut self, tree: &mut UiTree) -> Result<(), BundleError> {
        for &host in self.queries.scopes.keys() {
            if tree.kind(host).is_some() {
                tree.set_container_query_scope(host, None)
                    .map_err(tree_error)?;
            }
        }
        self.queries = Queries::default();
        Ok(())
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
        let Definitions {
            mut scopes,
            native_layout,
        } = self.queries.definitions(self, tree, store)?;
        for (&host, scope) in &mut scopes {
            let previous = self.queries.scopes.get(&host);
            scope.settled = previous.and_then(|scope| scope.settled);
            if let Some(previous) =
                previous.filter(|previous| previous.definition == scope.definition)
            {
                scope.mask = previous.mask;
            } else {
                tree.set_container_query_scope(host, Some(scope.definition.clone()))
                    .map_err(tree_error)?;
                // Revisit any settled normal style whose core registration changed.
                for &subscriber in &scope.subscribers {
                    mark(subscriber);
                }
            }
        }
        for &host in self.queries.scopes.keys() {
            if !scopes.contains_key(&host) && tree.kind(host).is_some() {
                tree.set_container_query_scope(host, None)
                    .map_err(tree_error)?;
            }
        }
        for &index in self.queries.subscribers.keys() {
            if self.queries.native_layout.get(&index) != native_layout.get(&index) {
                mark(index);
            }
        }
        self.queries.scopes = scopes;
        self.queries.native_layout = native_layout;
        self.queries.needs_refresh = false;
        Ok(())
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
                        style::variant(value, "size")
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

fn query_units(mount: &MountedBundle) -> (ViewportMetrics, f32) {
    mount
        .environment
        .map_or((ViewportMetrics::new([0.0; 2]), 1.0), |env| {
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
