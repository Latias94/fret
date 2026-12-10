//! Installs lexical portal and container dependencies after handles are bound.

use std::collections::BTreeMap;

use fret_core::{
    NodeId, UiTree,
    behaviors::{FocusScope, Layer, LayerKind, NavNeighbors, NavTarget, PortalClip, PortalModal},
    layout::{
        AnchorPlacement, AnchorPlacementSpec, ContainerBreakpoint, ContainerComparison,
        ContainerPredicate, ContainerQueryLayout, ContainerQueryRule, ContainerQueryScope,
        LayoutAxis, Length,
    },
};
use fret_loader::{
    OP_CONST_SCALAR, OP_EQ_NE_CMP, OP_LOAD_CONTAINER, OP_LOAD_TOKEN, OP_PURE_ARITH, SafeBytes,
    blake3_64,
};

use super::{
    DataStore, MountedOmegaBundle, OmegaBundle, OmegaLoadError, QUOTA, Retained, mount_error,
    pools, rom, style, tree_error, vm,
};
use crate::omega::bundle::ConstantValue;

impl MountedOmegaBundle {
    pub(super) fn observe_focus_requests(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        for (index, node) in self.nodes.iter().enumerate() {
            let Some(prop) = self.directive_property(node, "@focus:request") else {
                continue;
            };
            if self.environment.is_none()
                && self.bundle.dag(prop.binding.dag).is_some_and(|dag| {
                    dag.sources()
                        .any(|source| source.opcode == OP_LOAD_TOKEN && source.a < 2)
                })
            {
                continue;
            }
            let next = self.evaluate_directive(prop, index, tree, store, |value| {
                value.as_i64().map(crate::UiValue::I64)
            });
            let Some(next) = next else {
                store.cancel_focus_request(tree.id(), node.node);
                continue;
            };
            let previous = self.focus_observations.insert(node.node, next.clone());
            let seat = node
                .input_role
                .as_ref()
                .and_then(|role| {
                    self.input_roles
                        .iter()
                        .find_map(|(name, seat)| (name == role).then_some(*seat))
                })
                .unwrap_or(self.presentation_seat);
            if crate::motion::impulse_fired(previous.as_ref(), Some(&next))
                && self.seat_generations.get(&seat) == Some(&tree.input_seat_generation(seat))
                && let Some(request) = crate::patch::FocusRequest::capture(tree, node.node, seat)
            {
                store.queue_focus_request(tree, node.node, request);
            }
        }
    }

    pub(super) fn install_layout_scopes(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), OmegaLoadError> {
        self.install_focus_scopes(tree, store);
        self.refresh_portals(tree, store, true)?;
        self.install_queries(tree, store)
    }

    fn live_portal_seat_stamp(
        &self,
        tree: &UiTree,
        node: &Retained,
    ) -> Option<fret_core::SeatStamp> {
        let (seat, expected_gen) = match node.input_role.as_deref() {
            Some(role) => {
                let seat = self
                    .input_roles
                    .iter()
                    .find_map(|(name, seat)| (name == role).then_some(*seat))?;
                let expected = self.role_generations.get(role).copied()?;
                (seat, expected)
            }
            None => (self.presentation_seat, self.presentation_seat_generation),
        };
        (tree.input_seat_generation(seat) == expected_gen).then(|| tree.seat_stamp(seat))
    }

    pub(super) fn refresh_portals(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        validate_hidden: bool,
    ) -> Result<(), OmegaLoadError> {
        for site_pos in 0..self.portal_sites.len() {
            let index = self.portal_sites[site_pos];
            let node_id = self.nodes[index].node;
            let visible = self.nodes[index].visible;
            let exiting = self.nodes[index].exiting;
            let open = tree.layer_surface(node_id).is_some();
            if !visible {
                self.retired_portals.remove(&node_id);
                self.portal_seats.remove(&node_id);
                if open && !exiting {
                    let _ = tree.close_layer(node_id);
                }
            }
            let live_stamp = self.live_portal_seat_stamp(tree, &self.nodes[index]);
            if visible
                && let Some(&opened_stamp) = self.portal_seats.get(&node_id)
                && live_stamp != Some(opened_stamp)
            {
                self.portal_seats.remove(&node_id);
                self.retired_portals.insert(node_id);
                if open && !exiting {
                    let _ = tree.close_layer(node_id);
                }
            }
            let open = tree.layer_surface(node_id).is_some();
            if !validate_hidden
                && (!visible
                    || open
                    || self.retired_portals.contains(&node_id)
                    || live_stamp.is_none())
            {
                continue;
            }
            let node = &self.nodes[index];
            let to = self
                .directive(node, index, "@portal:to", tree, store)
                .ok_or_else(portal_error)?;
            let (host_index, host) = self.find_handle(to).ok_or_else(portal_error)?;
            if !host.portal_host {
                return Err(portal_error());
            }
            let surface = tree.interaction_root(host.node);
            let selector = |name: &str| Some(blake3_64(name.as_bytes()));
            let clip = if self
                .directive(host, host_index, "@portal_host:clip", tree, store)
                .map(|(_, hash)| hash)
                == selector("panel")
            {
                PortalClip::Panel
            } else {
                PortalClip::Surface
            };
            let modal = if self
                .directive(host, host_index, "@portal_host:modal", tree, store)
                .map(|(_, hash)| hash)
                == selector("local")
            {
                PortalModal::Local
            } else {
                PortalModal::Surface
            };
            let portal = tree
                .capture_portal_host(surface, host.node, clip, modal)
                .ok_or_else(portal_error)?;
            let anchor = self
                .directive(node, index, "@anchor_to:", tree, store)
                .or_else(|| self.directive(node, index, "@anchor_to:target", tree, store))
                .map(|target| {
                    let (_, target) = self.find_handle(target).ok_or_else(portal_error)?;
                    let placement =
                        self.directive(node, index, "@anchor_to:placement", tree, store);
                    let collision = self
                        .directive(node, index, "@anchor_to:collision", tree, store)
                        .map(|(_, hash)| hash);
                    Ok::<_, OmegaLoadError>(AnchorPlacementSpec {
                        target: target.node,
                        placement: anchor_placement(placement),
                        offset: [0.0; 2],
                        flip: collision == selector("flip") || collision == selector("flip_shift"),
                        clamp_to_viewport: collision == selector("shift")
                            || collision == selector("flip_shift"),
                    })
                })
                .transpose()?;
            if !visible {
                tree.park_layer(node_id).map_err(tree_error)?;
                continue;
            }
            if self.retired_portals.contains(&node_id) {
                continue;
            }
            let Some(stamp) = live_stamp else {
                continue;
            };
            let explicit_layer = self
                .directive(node, index, "@portal:layer", tree, store)
                .map(|(_, hash)| hash);
            let instance = &self.instances[node.instance];
            let owner = &self.rom.owners[&instance.owner];
            let is_modal = explicit_layer == selector("modal")
                || (explicit_layer.is_none()
                    && node.part_name.as_deref() == Some("content")
                    && owner.children(0).any(|(_, record)| {
                        record.tag == rom::WRAPS
                            && matches!(
                                self.bundle.string(record.symbol),
                                Some("headless::AlertDialog" | "headless::Dialog")
                            )
                    }));
            let layer = if is_modal {
                Layer::new(node_id, LayerKind::Modal).with(|layer| {
                    layer.dismiss_on_escape = true;
                    layer.initial_focus = self.nodes.iter().find_map(|part| {
                        (part.instance == node.instance
                            && part.visible
                            && part.part_name.as_deref() == Some("safe_action")
                            && std::iter::successors(tree.parent(part.node), |&id| tree.parent(id))
                                .any(|id| id == node_id))
                        .then_some(part.node)
                    });
                })
            } else if explicit_layer == selector("popover") {
                Layer::new(node_id, LayerKind::Popover)
            } else {
                Layer::new(node_id, LayerKind::Persistent)
            };
            if let Some(anchor) = anchor
                && let Some(context) = tree.context_menu_command_context(surface, anchor.target)
            {
                tree.set_next_layer_command_context(node_id, context);
            }
            tree.open_omega_portal_for_seat(portal, layer, anchor, stamp.seat)
                .map_err(tree_error)?;
            self.portal_seats.insert(node_id, stamp);
        }
        Ok(())
    }

    fn install_focus_scopes(&self, tree: &mut UiTree, store: &DataStore) {
        for (index, node) in self.nodes.iter().enumerate().rev() {
            let scope = self.directive(node, index, "@focus:scope", tree, store);
            let remember = self
                .directive_property(node, "@focus:remember")
                .and_then(|prop| {
                    self.evaluate_directive(prop, index, tree, store, |value| value.as_bool())
                })
                == Some(true);
            if scope.is_some() || remember {
                let hash = scope.map(|(_, hash)| hash);
                let roving = hash == Some(blake3_64(b"roving"));
                let mut tab_order = Vec::new();
                if roving {
                    let mut children: Vec<_> =
                        tree.children(node.node).iter().rev().copied().collect();
                    while let Some(child) = children.pop() {
                        if tree.navigation_scope(child) == child {
                            continue;
                        }
                        if tree.focus_mode(child) == fret_core::FocusMode::All {
                            tab_order.push(child);
                        }
                        children.extend(tree.children(child).iter().rev().copied());
                    }
                }
                tree.set_focus_scope(
                    node.node,
                    Some(FocusScope {
                        trap: hash == Some(blake3_64(b"trap")),
                        roving,
                        remember_last: remember,
                        tab_order,
                        ..FocusScope::default()
                    }),
                );
            }
        }
        for (index, node) in self.nodes.iter().enumerate() {
            let block = self
                .directive(node, index, "@focus:unavailable", tree, store)
                .is_some_and(|(_, hash)| hash == blake3_64(b"block"));
            let mut link = |name| {
                let Some(target) = self.directive(node, index, name, tree, store) else {
                    return NavTarget::Auto;
                };
                if target.1 == blake3_64(b"auto") {
                    return NavTarget::Auto;
                }
                if target.1 == blake3_64(b"block") {
                    return NavTarget::Block;
                }
                match (self.find_handle(target), block) {
                    (Some((_, target)), false) => NavTarget::Node(target.node),
                    (Some((_, target)), true) => NavTarget::NodeOrBlock(target.node),
                    (None, true) => NavTarget::Block,
                    (None, false) => NavTarget::Auto,
                }
            };
            let links = NavNeighbors {
                up: link("@focus:up"),
                down: link("@focus:down"),
                left: link("@focus:left"),
                right: link("@focus:right"),
                ..NavNeighbors::default()
            };
            if links != NavNeighbors::default() {
                tree.set_nav_neighbors(node.node, Some(links));
            }
        }
    }

    fn directive(
        &self,
        node: &Retained,
        index: usize,
        name: &str,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Option<(usize, u64)> {
        let prop = self.directive_property(node, name)?;
        let result = self.evaluate_directive(prop, index, tree, store, |value| value.as_u64())?;
        Some((prop.instance, result))
    }

    fn directive_property<'a>(
        &self,
        node: &'a Retained,
        name: &str,
    ) -> Option<&'a super::Property> {
        node.props
            .iter()
            .rev()
            .find(|prop| self.bundle.string(prop.binding.name) == Some(name))
    }

    fn evaluate_directive<T>(
        &self,
        prop: &super::Property,
        index: usize,
        tree: &mut UiTree,
        store: &DataStore,
        project: impl FnOnce(vm::ValueRef<'_>) -> Option<T>,
    ) -> Option<T> {
        let input = style::Inputs::app(self, store, Some(prop.instance), Some(index), Some(tree));
        let result = vm::evaluate(&self.bundle, prop.binding.dag, &input, tree).ok()?;
        project(result.value())
    }

    fn find_handle(&self, (instance, hash): (usize, u64)) -> Option<(usize, &Retained)> {
        let &id = self
            .instances
            .get(instance)?
            .handles
            .iter()
            .find_map(|(name, id)| (blake3_64(name.as_bytes()) == hash).then_some(id))?;
        self.nodes
            .iter()
            .enumerate()
            .find(|(_, node)| node.node == id)
    }

    fn install_queries(&self, tree: &mut UiTree, store: &DataStore) -> Result<(), OmegaLoadError> {
        let density = self.environment.map_or(1.0, |env| env.scale);
        let font = self
            .environment
            .map_or(16.0, |env| env.viewport.root_font_size);
        let mut scopes: BTreeMap<usize, ContainerQueryScope> = BTreeMap::new();
        for (index, node) in self.nodes.iter().enumerate() {
            for prop in &node.props {
                let Some(query) = prop
                    .guards
                    .iter()
                    .find(|guard| style::container_condition(&self.bundle, guard.dag))
                else {
                    continue;
                };
                let host = self.query_host(index).ok_or_else(|| {
                    mount_error("E306", "container predicate has no lexical scope")
                })?;
                let scope = scopes.entry(host).or_default();
                let breakpoint = read_breakpoint(
                    &self.bundle,
                    &self.pools,
                    query.dag,
                    self.environment,
                    density,
                    font,
                )
                .ok_or_else(|| {
                    mount_error(
                        "E304",
                        "container predicate is not a supported border-box comparison",
                    )
                })?;
                let ordinal = if let Some(ordinal) = scope
                    .breakpoints
                    .iter()
                    .position(|value| value == &breakpoint)
                {
                    ordinal
                } else {
                    let ordinal = scope.breakpoints.len();
                    if ordinal == 8 {
                        return Err(QUOTA.into());
                    }
                    scope.breakpoints.push(breakpoint);
                    ordinal
                };
                let name = self.bundle.string(prop.binding.name).ok_or(rom::INVALID)?;
                let input =
                    style::Inputs::app(self, store, Some(prop.instance), Some(index), Some(tree));
                let Ok(output) = vm::evaluate(&self.bundle, prop.binding.dag, &input, tree) else {
                    continue;
                };
                let mut style = node.defaults.style.clone();
                style::project_layout_and_paint(&mut style, name, output.value(), density, font);
                let mut layout = ContainerQueryLayout::default();
                match name {
                    "w" => layout.w = style.w,
                    "h" => layout.h = style.h,
                    "gap" => layout.gap = Some(style.gap),
                    "row_gap" => layout.row_gap = style.row_gap,
                    "column_gap" => layout.column_gap = style.column_gap,
                    "display" => layout.display = Some(style.display_mode),
                    "dir" | "axis" => layout.flow_axis = Some(style.flow_axis),
                    "wrap" => layout.wrap = Some(style.flex_wrap),
                    "padding" | "pad" => layout.padding = Some(style.padding),
                    "align" | "align_x" | "align_y" => layout.align_items = Some(style.align_items),
                    "distribute" => layout.justify_content = Some(style.justify_content),
                    _ => continue,
                }
                scope.rules.push(ContainerQueryRule {
                    breakpoint: ordinal as u8,
                    target: node.node,
                    layout,
                });
            }
        }
        for (index, scope) in scopes {
            let host: NodeId = self.nodes.get(index).ok_or(rom::INVALID)?.node;
            tree.set_container_query_scope(host, Some(scope))
                .map_err(tree_error)?;
        }
        Ok(())
    }

    fn query_host(&self, index: usize) -> Option<usize> {
        let mut current = Some(index);
        while let Some(index) = current {
            let node = self.nodes.get(index)?;
            if node
                .props
                .iter()
                .any(|prop| self.bundle.string(prop.binding.name) == Some("@container:axis"))
            {
                return Some(index);
            }
            if node
                .props
                .iter()
                .any(|prop| self.bundle.string(prop.binding.name) == Some("@portal:to"))
            {
                return None;
            }
            current = node.parent;
        }
        None
    }
}

fn read_breakpoint(
    bundle: &OmegaBundle,
    pools: &pools::Pools,
    id: u32,
    env: Option<crate::SurfaceEnvironment>,
    density: f32,
    font: f32,
) -> Option<ContainerBreakpoint> {
    let dag = bundle.dag(id)?;
    let ops = dag.ops.as_chunks::<8>().0;
    // The compiler uses an ordered comparison for each axis, with an optional
    // short-circuit conjunction. Thresholds must be static Length constants or tokens.
    let mut predicates = smallvec::SmallVec::<[ContainerPredicate; 2]>::new();
    for bytes in ops {
        let op = SafeBytes(bytes);
        let mode = op.u16_le(6)?;
        if !matches!(bytes[0], OP_PURE_ARITH | OP_EQ_NE_CMP) {
            continue;
        }
        let a = ops
            .get(usize::from(op.u16_le(2)?))
            .map(|op| SafeBytes(op))?;
        let b = ops
            .get(usize::from(op.u16_le(4)?))
            .map(|op| SafeBytes(op))?;
        let (axis, length, reversed) = match (a.u8_at(0)?, b.u8_at(0)?) {
            (OP_LOAD_CONTAINER, _) => (a.u16_le(2)?, b, false),
            (_, OP_LOAD_CONTAINER) => (b.u16_le(2)?, a, true),
            _ => continue,
        };
        let comparison = match (bytes[0], mode, reversed) {
            (OP_EQ_NE_CMP, 0, _) => ContainerComparison::Equal,
            (OP_PURE_ARITH, 7, false) | (OP_PURE_ARITH, 9, true) => ContainerComparison::Less,
            (OP_PURE_ARITH, 8, false) | (OP_PURE_ARITH, 10, true) => ContainerComparison::AtMost,
            (OP_PURE_ARITH, 9, false) | (OP_PURE_ARITH, 7, true) => ContainerComparison::Greater,
            (OP_PURE_ARITH, 10, false) | (OP_PURE_ARITH, 8, true) => ContainerComparison::AtLeast,
            _ => return None,
        };
        let bits = match length.u8_at(0)? {
            OP_CONST_SCALAR => {
                let ConstantValue::Bits(bits) = bundle
                    .constant(dag.const_base.checked_add(u32::from(length.u16_le(2)?))?)?
                    .value
                else {
                    return None;
                };
                bits
            }
            OP_LOAD_TOKEN => pools
                .value(length.u16_le(2)?, length.u16_le(4)?, None)?
                .bits(),
            _ => return None,
        };
        let [w, h] = env.map_or([0.0, 0.0], |env| env.viewport.size);
        let threshold = match pools::length(bits, density)? {
            Length::Px(n) => n,
            Length::Rem(n) => n * font,
            Length::Vw(n) => n / 100.0 * w,
            Length::Vh(n) => n / 100.0 * h,
            Length::Vmin(n) => n / 100.0 * w.min(h),
            Length::Vmax(n) => n / 100.0 * w.max(h),
            _ => return None,
        };
        if !threshold.is_finite() || threshold < 0.0 || predicates.len() >= 2 {
            return None;
        }
        predicates.push(ContainerPredicate {
            axis: if axis == 0 {
                LayoutAxis::X
            } else {
                LayoutAxis::Y
            },
            comparison,
            threshold,
        });
    }
    match &predicates[..] {
        [predicate] => Some(ContainerBreakpoint {
            predicate: *predicate,
            and: None,
        }),
        [predicate, second] => Some(ContainerBreakpoint {
            predicate: *predicate,
            and: Some(*second),
        }),
        _ => None,
    }
}

fn anchor_placement(hash: Option<(usize, u64)>) -> AnchorPlacement {
    let placements = [
        ("top_start", AnchorPlacement::TopStart),
        ("top", AnchorPlacement::Top),
        ("top_end", AnchorPlacement::TopEnd),
        ("bottom", AnchorPlacement::Bottom),
        ("bottom_end", AnchorPlacement::BottomEnd),
        ("start", AnchorPlacement::Start),
        ("end", AnchorPlacement::End),
    ];
    placements
        .into_iter()
        .find(|(name, _)| hash.is_some_and(|(_, hash)| hash == blake3_64(name.as_bytes())))
        .map_or(AnchorPlacement::BottomStart, |(_, placement)| placement)
}

fn portal_error() -> OmegaLoadError {
    mount_error("E310", "portal host or anchor is unavailable")
}
