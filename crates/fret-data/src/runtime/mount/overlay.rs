//! Installs focus and decorator attachments after handles are bound.

use std::collections::{BTreeMap, BTreeSet};

use fret_core::{
    NodeId, UiTree,
    behaviors::{FocusScope, NavNeighbors, NavTarget},
    value::NodeKey,
};
use fret_loader::{OP_LOAD_TOKEN, blake3_64};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BundleError, DataStore, MountedBundle, Retained, mount_error, style, vm};
use crate::{
    patch::{DecoratorAttachment, TagSpec},
    schema::PartRole,
};

pub(super) type Dependencies = BTreeMap<usize, SmallVec<[usize; 2]>>;

pub(super) struct ScrollReveal {
    key: SmolStr,
    occupant: fret_core::OccupantId,
    pending: bool,
    searched: Option<(u64, u64)>,
}

impl MountedBundle {
    pub(super) fn update_scroll_reveal(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        key: Option<SmolStr>,
    ) {
        let Some((key, occupant)) = key.zip(tree.occupant_id(node)) else {
            self.scroll_reveals.remove(&node);
            return;
        };
        if self
            .scroll_reveals
            .get(&node)
            .is_some_and(|old| old.key == key && old.occupant == occupant)
        {
            return;
        }
        self.scroll_reveals.insert(
            node,
            ScrollReveal {
                key,
                occupant,
                pending: true,
                searched: None,
            },
        );
    }

    pub(super) fn refresh_scroll_reveals(&mut self, tree: &mut UiTree, store: &DataStore) {
        let mut requests = std::mem::take(&mut self.scroll_reveals);
        let revision = (tree.settled_layout_revision(), store.value_revision());
        requests.retain(|&node, request| {
            if !request.occupant.is_live_in(tree) {
                return false;
            }
            if !request.pending || request.searched == Some(revision) {
                return true;
            }
            let surface = tree.interaction_root(node);
            if !tree.has_settled_surface_layout(surface) || !tree.is_available(node) {
                return true;
            }
            request.searched = Some(revision);
            if let Some(target) = self.scroll_reveal_target(node, &request.key, tree, store) {
                let _ = tree.scroll_into_view(surface, target);
                request.pending = false;
            }
            true
        });
        self.scroll_reveals = requests;
    }

    fn scroll_reveal_target(
        &self,
        scroll: NodeId,
        key: &str,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Option<NodeId> {
        let key = NodeKey::decode(key)?;
        let mut children: SmallVec<[NodeId; 16]> =
            tree.children(scroll).iter().rev().copied().collect();
        while let Some(node) = children.pop() {
            if tree.portal_host(node).is_some() || !tree.is_available(node) {
                continue;
            }
            if tree.bounds(node).is_some()
                && (tree.key(node).and_then(NodeKey::decode) == Some(key)
                    || self.item_key_matches(node, key, tree, store))
            {
                return Some(node);
            }
            children.extend(tree.children(node).iter().rev().copied());
        }
        None
    }

    fn item_key_matches(
        &self,
        node: NodeId,
        key: NodeKey<'_>,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> bool {
        let Some(index) = self.node_index(node) else {
            return false;
        };
        let Some(prop) = self.nodes[index].props.iter().rev().find(|prop| {
            self.bundle.string(prop.binding.name) == Some("item_key")
                && style::gates_pass(self, &prop.guards, store, tree, index)
        }) else {
            return false;
        };
        let inputs = style::Inputs::app(self, store, Some(prop.instance), Some(index), Some(tree));
        vm::evaluate_with(
            &self.bundle,
            prop.binding.dag,
            &inputs,
            tree,
            |output, tree| style::node_key(output.value(), &self.bundle, tree) == Some(key),
        )
        .unwrap_or(false)
    }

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

    pub(super) fn portal_controller(&self, index: usize) -> Option<(usize, TagSpec)> {
        // A presence port governs the controller's content part. Trigger and action
        // parts can still declare independent portals of their own.
        let node = &self.nodes[index];
        if node.part_name.as_deref() != Some("content") {
            return None;
        }
        let owner = self.layer_part_owner(index)?;
        let spec = crate::schema::registered_tag(&self.tags, &self.nodes[owner].tag)?;
        spec.presence_property()?;
        Some((owner, *spec))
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
        if previous.is_none() {
            self.install_queries(tree, store, None)?;
        }
        Ok(())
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

    pub(super) fn directive(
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

    pub(super) fn directive_property<'a>(
        &self,
        node: &'a Retained,
        name: &str,
    ) -> Option<&'a super::Property> {
        node.props
            .iter()
            .rev()
            .find(|prop| self.bundle.string(prop.binding.name) == Some(name))
    }

    pub(super) fn portal_bool(
        &self,
        index: usize,
        name: &str,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Option<bool> {
        let property = self.nodes[index].props.iter().rev().find(|prop| {
            self.bundle.string(prop.binding.name) == Some(name)
                && style::gates_pass(self, &prop.guards, store, tree, index)
        })?;
        self.evaluate_directive(property, index, tree, store, |value| value.as_bool())
    }

    pub(super) fn evaluate_directive<T>(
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

    pub(super) fn find_handle(&self, (instance, hash): (usize, u64)) -> Option<(usize, &Retained)> {
        let id = self.scoped_handle(instance, hash)?;
        let index = self.node_index(id)?;
        Some((index, &self.nodes[index]))
    }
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

pub(super) fn cyclic(graph: &Dependencies) -> bool {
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
