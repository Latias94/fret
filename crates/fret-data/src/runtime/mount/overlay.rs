//! Installs lexical portal and container dependencies after handles are bound.

use std::collections::{BTreeMap, BTreeSet};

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
use smallvec::SmallVec;

use super::{
    BundleError, DataStore, FretBundle, MountedBundle, QUOTA, Retained, mount_error, pools, rom,
    style, tree_error, vm,
};
use crate::{
    patch::{DecoratorAttachment, TagSpec},
    runtime::bundle::ConstantValue,
    schema::PartRole,
};

type Dependencies = BTreeMap<usize, SmallVec<[usize; 2]>>;

impl MountedBundle {
    #[cfg(feature = "source")]
    pub(crate) fn collect_closing_layers(
        &self,
        tree: &UiTree,
        store: &DataStore,
        closing: &mut SmallVec<[NodeId; 4]>,
    ) {
        for layer in tree.layers().paint_order() {
            let root = layer.root;
            if tree.layer_open_generation(root).is_none() || !tree.can_retain_exit(root) {
                continue;
            }
            let Some(owner) = self
                .node_index(root)
                .and_then(|index| self.layer_part_owner(index))
            else {
                continue;
            };
            let Some(property) = self.presence_property(owner) else {
                continue;
            };
            let node = self.nodes[owner].node;
            if self.active_property(store, node, property) == Some(&crate::UiValue::Bool(true))
                && self.projected_property(tree, store, node, property)
                    == Some(crate::UiValue::Bool(false))
            {
                closing.push(root);
            }
        }
    }

    pub(super) fn presence_property(&self, index: usize) -> Option<&'static str> {
        crate::schema::registered_tag(&self.tags, &self.nodes[index].tag)?.presence_property()
    }

    pub(super) fn layer_part_owner(&self, index: usize) -> Option<usize> {
        let node = &self.nodes[index];
        let part = node.part_name.as_deref()?;
        let owner = self.part_owner_index(node.parent)?;
        let spec = crate::schema::registered_tag(&self.tags, &self.nodes[owner].tag)?;
        spec.parts()
            .iter()
            .any(|entry| entry.name == part)
            .then_some(owner)
    }

    pub(super) fn freeze_closing_layers(&mut self, tree: &UiTree, owner: usize) {
        let closing: SmallVec<[_; 4]> = tree
            .layers()
            .paint_order()
            .filter_map(|layer| {
                let index = self.node_index(layer.root)?;
                (self.layer_part_owner(index) == Some(owner)
                    && tree.layer_open_generation(layer.root).is_some()
                    && tree.can_retain_exit(layer.root))
                .then_some(layer.root)
            })
            .collect();
        self.closing_layers.extend(closing);
    }

    pub(super) fn observe_focus_requests(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        for &index in &self.focus_sites {
            let index = index as usize;
            let node = &self.nodes[index];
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
        previous: Option<&Self>,
    ) -> Result<(), BundleError> {
        self.install_focus_scopes(tree, store);
        self.install_decorators(tree, store)?;
        self.validate_parts(tree, store, previous)?;
        self.validate_portal_topology(tree, store)?;
        self.refresh_portals(tree, store)?;
        self.install_queries(tree, store)
    }

    /// Returns the admitted interaction attachments of the active projection.
    pub fn decorator_attachments(&self) -> &[DecoratorAttachment] {
        &self.decorators
    }

    fn install_decorators(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        let mut edges = Vec::with_capacity(self.decorator_sites.len());
        let mut graph = Dependencies::new();
        let mut counts = BTreeMap::<usize, usize>::new();
        let mut claims = BTreeSet::new();
        let spec = |node: &Retained| {
            crate::schema::registered_tag(&self.tags, &node.tag)
                .or_else(|| crate::schema::builtin_tag(&node.tag))
        };
        for &index in &self.decorator_sites {
            let node = &self.nodes[index];
            let target = self
                .directive(node, index, "@attach_to:", tree, store)
                .or_else(|| self.directive(node, index, "@attach_to:target", tree, store))
                .ok_or_else(attachment_error)?;
            // The target is a lexical handle and can be absent from this projection.
            let Some((primary_index, primary)) = self.find_handle(target) else {
                continue;
            };
            let secondary = spec(node).ok_or_else(attachment_error)?;
            let owner = spec(primary).ok_or_else(attachment_error)?;
            if attachment_routes(secondary, PartRole::Decorator)
                .next()
                .is_none()
                || attachment_routes(owner, PartRole::Primary).next().is_none()
            {
                return Err(attachment_error());
            }
            let route = self
                .directive(node, index, "@attach_to:route", tree, store)
                .map(|(_, hash)| {
                    attachment_routes(secondary, PartRole::Decorator)
                        .flatten()
                        .copied()
                        .find(|route| blake3_64(route.as_bytes()) == hash)
                        .filter(|route| {
                            attachment_routes(owner, PartRole::Primary)
                                .flatten()
                                .copied()
                                .any(|grant| grant == *route)
                        })
                        .ok_or_else(attachment_error)
                })
                .transpose()?;
            let count = counts.entry(primary_index).or_default();
            *count += 1;
            if *count > 8 {
                return Err(attachment_error());
            }
            if route.is_some_and(|route| !claims.insert((primary_index, route))) {
                return Err(mount_error(
                    "E205",
                    "conflicting exclusive attachment route",
                ));
            }
            graph.entry(index).or_default().push(primary_index);
            edges.push(DecoratorAttachment {
                decorator: node.node,
                primary: primary.node,
                route: route.map(Into::into),
            });
        }
        if cyclic(&graph) {
            return Err(attachment_error());
        }
        self.decorators = edges;
        Ok(())
    }

    fn validate_portal_topology(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        let portals = self.portal_sites.iter().copied().collect::<BTreeSet<_>>();
        let mut dependencies = Dependencies::new();
        for &index in &self.portal_sites {
            let node = &self.nodes[index];
            let to = self
                .directive(node, index, "@portal:to", tree, store)
                .ok_or_else(portal_error)?;
            let (host, target) = self.find_handle(to).ok_or_else(portal_error)?;
            if !target.portal_host || !tree.same_interaction_mount(node.node, target.node) {
                return Err(portal_error());
            }
            let mut targets = SmallVec::<[usize; 2]>::from_slice(&[host]);
            if let Some(Some((anchor, target))) = self.portal_anchor(index, tree, store)? {
                if !tree.same_interaction_mount(node.node, target.node) {
                    return Err(portal_error());
                }
                targets.push(anchor);
            }
            let upstream = dependencies.entry(index).or_default();
            for target in targets {
                upstream.extend(
                    std::iter::successors(Some(target), |&node| self.nodes[node].parent)
                        .filter(|node| portals.contains(node)),
                );
            }
        }
        if cyclic(&dependencies) {
            return Err(portal_error());
        }
        Ok(())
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
    ) -> Result<(), BundleError> {
        for site_pos in 0..self.portal_sites.len() {
            let index = self.portal_sites[site_pos];
            let node_id = self.nodes[index].node;
            // Controller-managed overlay parts with a presence property (e.g. Dialog,
            // AlertDialog, Popover, Tooltip, Select, Combobox, Menu) own their own
            // open/close/park lifecycle in BaseRuntime while still inheriting their
            // authored portal host and anchor placement.
            let managed = self
                .layer_part_owner(index)
                .filter(|&owner| self.presence_property(owner).is_some());
            let authored_open = if managed.is_some() {
                true
            } else {
                self.directive_property(&self.nodes[index], "open")
                    .and_then(|prop| {
                        self.evaluate_directive(prop, index, tree, store, |v| v.as_bool())
                    })
                    .unwrap_or(true)
            };
            let visible = self.nodes[index].visible && authored_open;
            let exiting = self.nodes[index].exiting;
            let open = tree.layer_surface(node_id).is_some();
            if !visible {
                self.retired_portals.remove(&node_id);
                self.portal_seats.remove(&node_id);
                if open && !exiting {
                    let _ = tree.close_layer(node_id);
                }
                if !exiting {
                    tree.park_layer(node_id).map_err(tree_error)?;
                }
                continue;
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
            let Some(stamp) = live_stamp else {
                if managed.is_some() {
                    tree.configure_managed_portal(node_id, None, None)
                        .map_err(tree_error)?;
                }
                continue;
            };
            let anchor = match self.portal_anchor(index, tree, store)? {
                Some(Some((_, target))) if tree.is_available(target.node) => Some(target.node),
                Some(_) => {
                    self.portal_seats.remove(&node_id);
                    if managed.is_some() {
                        tree.configure_managed_portal(node_id, None, None)
                            .map_err(tree_error)?;
                    }
                    if open {
                        let _ = tree.close_layer(node_id);
                    }
                    tree.park_layer(node_id).map_err(tree_error)?;
                    continue;
                }
                None => None,
            };
            if managed.is_none() && (open || self.retired_portals.contains(&node_id)) {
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
            let portal = tree.capture_portal_host(surface, host.node, clip, modal);
            let anchor = anchor.map(|target| {
                let placement = self.directive(node, index, "@anchor_to:placement", tree, store);
                let collision = self
                    .directive(node, index, "@anchor_to:collision", tree, store)
                    .map(|(_, hash)| hash);
                AnchorPlacementSpec {
                    target,
                    placement: anchor_placement(placement),
                    offset: [0.0; 2],
                    flip: collision == selector("flip") || collision == selector("flip_shift"),
                    clamp_to_viewport: collision == selector("shift")
                        || collision == selector("flip_shift"),
                }
            });
            if let Some(owner) = managed {
                let destination =
                    portal.map(|host| (host, tree.capture_presentation_seat(stamp.seat)));
                if tree
                    .configure_managed_portal(node_id, destination, anchor)
                    .map_err(tree_error)?
                {
                    self.changed_properties.insert(self.nodes[owner].node);
                }
                continue;
            }
            let Some(portal) = portal else {
                tree.park_layer(node_id).map_err(tree_error)?;
                continue;
            };
            let explicit_layer = self
                .directive(node, index, "@portal:layer", tree, store)
                .or_else(|| self.directive(node, index, "layer", tree, store))
                .map(|(_, hash)| hash);
            let dismiss_on_escape =
                self.directive_property(node, "dismiss_on_escape")
                    .and_then(|prop| {
                        self.evaluate_directive(prop, index, tree, store, |v| v.as_bool())
                    });
            let dismiss_on_backdrop = self
                .directive_property(node, "dismiss_on_backdrop")
                .and_then(|prop| {
                    self.evaluate_directive(prop, index, tree, store, |v| v.as_bool())
                });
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
            let mut layer = if is_modal {
                Layer::new(node_id, LayerKind::Modal).with(|layer| {
                    layer.dismiss_on_escape = dismiss_on_escape.unwrap_or(true);
                    layer.dismiss_on_backdrop = dismiss_on_backdrop.unwrap_or(false);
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
            } else if explicit_layer == selector("tooltip") {
                Layer::new(node_id, LayerKind::Tooltip)
            } else if explicit_layer == selector("hover_card") {
                Layer::new(node_id, LayerKind::HoverCard)
            } else if explicit_layer == selector("menu") {
                Layer::new(node_id, LayerKind::Menu)
            } else {
                Layer::new(node_id, LayerKind::Persistent)
            };
            if !is_modal {
                if let Some(escape) = dismiss_on_escape {
                    layer.dismiss_on_escape = escape;
                }
                if let Some(backdrop) = dismiss_on_backdrop {
                    layer.dismiss_on_backdrop = backdrop;
                }
            }
            if let Some(anchor) = anchor
                && let Some(context) = tree.context_menu_command_context(surface, anchor.target)
            {
                tree.set_next_layer_command_context(node_id, context);
            }
            tree.open_portal_overlay_for_seat(portal, layer, anchor, stamp.seat)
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
        vm::evaluate_with(&self.bundle, prop.binding.dag, &input, tree, |result, _| {
            project(result.value())
        })
        .ok()
        .flatten()
    }

    fn find_handle(&self, (instance, hash): (usize, u64)) -> Option<(usize, &Retained)> {
        let id = self.scoped_handle(instance, hash)?;
        let index = self.node_index(id)?;
        Some((index, &self.nodes[index]))
    }

    fn portal_anchor(
        &self,
        index: usize,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<Option<Option<(usize, &Retained)>>, BundleError> {
        let node = &self.nodes[index];
        let Some((instance, hash)) = self
            .directive(node, index, "@anchor_to:", tree, store)
            .or_else(|| self.directive(node, index, "@anchor_to:target", tree, store))
        else {
            return Ok(None);
        };
        if let Some(anchor) = self.find_handle((instance, hash)) {
            return Ok(Some(Some(anchor)));
        }
        let frame = &self.instances[instance];
        let owner = &self.rom.owners[&self.instances[frame.state_scope].owner];
        let mut branch_end = 0;
        for (index, record) in owner.records.iter().enumerate() {
            if matches!(record.tag, rom::IF | rom::MATCH) {
                branch_end = branch_end.max(record.end);
            } else if index < branch_end
                && record.tag == rom::NODE
                && self
                    .bundle
                    .string(record.handle)
                    .is_some_and(|name| blake3_64(name.as_bytes()) == hash)
            {
                return Ok(Some(None));
            }
        }
        Err(portal_error())
    }

    fn install_queries(&self, tree: &mut UiTree, store: &DataStore) -> Result<(), BundleError> {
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
                let Ok(style) =
                    vm::evaluate_with(&self.bundle, prop.binding.dag, &input, tree, |output, _| {
                        let mut style = node.defaults.style.clone();
                        style::project_layout_and_paint(
                            &mut style,
                            name,
                            output.value(),
                            density,
                            font,
                        );
                        style
                    })
                else {
                    continue;
                };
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
    bundle: &FretBundle,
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

fn portal_error() -> BundleError {
    mount_error("E310", "portal host or anchor is unavailable")
}

fn attachment_error() -> BundleError {
    mount_error("E205", "invalid or conflicting decorator attachment")
}

fn attachment_routes(
    spec: &TagSpec,
    role: PartRole,
) -> impl Iterator<Item = &'static [&'static str]> {
    spec.root_part
        .filter(move |(part, _)| *part == role)
        .map(|(_, routes)| routes)
        .into_iter()
        .chain(
            spec.parts()
                .iter()
                .filter(move |part| part.role == role)
                .map(|part| part.routes),
        )
}

fn cyclic(graph: &Dependencies) -> bool {
    let mut active = BTreeSet::new();
    let mut done = BTreeSet::new();
    for &start in graph.keys() {
        let mut visits = SmallVec::<[(usize, bool); 16]>::from_slice(&[(start, false)]);
        while let Some((node, leaving)) = visits.pop() {
            if leaving {
                active.remove(&node);
                done.insert(node);
            } else if !done.contains(&node) {
                if !active.insert(node) {
                    return true;
                }
                visits.push((node, true));
                visits.extend(
                    graph
                        .get(&node)
                        .into_iter()
                        .flatten()
                        .map(|&node| (node, false)),
                );
            }
        }
    }
    false
}
