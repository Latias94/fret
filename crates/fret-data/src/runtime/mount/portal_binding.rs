//! Owns the opening credential and authored presentation policy for each portal.

use std::{collections::BTreeSet, sync::Arc};

use fret_core::{
    CommandContext, NodeId, OccupantId, PseudoState, SeatStamp, UiTree,
    behaviors::{
        BehindPolicy, FallbackStrategy, FloatingSpec, Layer, LayerKind, OffscreenPolicy,
        OpenPresentation, OpeningId, PlacementPipeline, PlacementStep, PlacementTarget, PortalClip,
        PortalHost, PortalModal, PresentationSeat, PresentationSource, PresentationUpdate,
    },
    layout::AnchorPlacement,
};
use fret_loader::blake3_64;
use smallvec::SmallVec;

use super::{BundleError, DataStore, MountedBundle, mount_error, overlay, rom, tree_error};

#[derive(Default)]
pub(super) enum PortalBinding {
    #[default]
    Parked,
    SeatRetired,
    Open {
        opening: OpeningId,
        policy: Box<PortalPolicy>,
    },
}

#[derive(PartialEq)]
pub(super) struct PortalPolicy {
    host: PortalHost,
    seat: PresentationSeat,
    anchor: Option<OccupantId>,
    floating: Option<FloatingSpec>,
    kind: LayerKind,
    initial_focus: Option<NodeId>,
    dismiss_on_escape: bool,
    dismiss_on_backdrop: bool,
    dismiss_on_blur: bool,
    dismiss_on_wheel: bool,
    command: Option<Arc<CommandContext>>,
}

impl PortalPolicy {
    fn request(&self, node: NodeId) -> OpenPresentation<'_> {
        let layer = Layer::new(node, self.kind).with(|layer| {
            layer.initial_focus = self.initial_focus;
            layer.dismiss_on_escape = self.dismiss_on_escape;
            layer.dismiss_on_backdrop = self.dismiss_on_backdrop;
            layer.dismiss_on_blur = self.dismiss_on_blur;
            layer.dismiss_on_wheel = self.dismiss_on_wheel;
        });
        let mut request = OpenPresentation::portal_overlay(self.host, layer, self.seat);
        request.floating = self.floating;
        if let Some(context) = &self.command {
            request.source = PresentationSource::CommandContext(Arc::clone(context));
        }
        request
    }

    fn can_update(&self, prior: &Self) -> bool {
        self.host == prior.host
            && self.seat == prior.seat
            && self.kind == prior.kind
            && self.command == prior.command
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Endpoint {
    Host,
    Anchor,
}

#[derive(Clone, Copy)]
struct PortalTargets {
    host: Option<usize>,
    anchor: Option<usize>,
    anchored: bool,
    owner: usize,
}

impl MountedBundle {
    pub(super) fn foreign_portal_opening(&self, node: NodeId, tree: &UiTree) -> bool {
        let owned = self.portal_bindings.get(&node);
        tree.layer_surface(node).is_some()
            && !matches!(owned, Some(PortalBinding::Open { opening, .. })
                if tree.retained_opening_id(node) == Some(*opening))
    }

    pub(super) fn validate_portal_topology(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        let portals = self.portal_sites.iter().copied().collect::<BTreeSet<_>>();
        let mut dependencies = overlay::Dependencies::new();
        for &index in &self.portal_sites {
            let targets = self.portal_targets(index, tree, store)?;
            let upstream = dependencies.entry(index).or_default();
            for target in targets.host.into_iter().chain(targets.anchor) {
                upstream.extend(
                    std::iter::successors(Some(target), |&node| self.nodes[node].parent)
                        .filter(|node| portals.contains(node)),
                );
            }
        }
        if overlay::cyclic(&dependencies) {
            return Err(portal_error());
        }
        Ok(())
    }

    pub(super) fn refresh_portals(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        for position in 0..self.portal_sites.len() {
            let index = self.portal_sites[position];
            let node = &self.nodes[index];
            let id = node.node;
            if tree.kind(id).is_none() || tree.is_exiting_snapshot(id) || node.exiting {
                continue;
            }
            // Presence controllers own open/close/park lifecycle while still inheriting
            // their authored portal host, seat, and anchor placement.
            if let Some(owner) = self
                .layer_part_owner(index)
                .filter(|&owner| self.presence_property(owner).is_some())
            {
                let destination_and_floating = if !node.visible {
                    None
                } else if let Some(stamp) = self.live_portal_seat_stamp(tree, index) {
                    let targets = self.portal_targets(index, tree, store)?;
                    self.portal_policy(index, targets, stamp, tree, store)?
                        .map(|policy| ((policy.host, policy.seat), policy.floating))
                } else {
                    None
                };
                let (destination, floating) = match destination_and_floating {
                    Some((destination, floating)) => (Some(destination), floating),
                    None => (None, None),
                };
                if tree
                    .configure_managed_portal(id, destination, floating)
                    .map_err(tree_error)?
                {
                    self.changed_properties.insert(self.nodes[owner].node);
                }
                continue;
            }
            if self.foreign_portal_opening(id, tree) {
                continue;
            }
            let authored_open = self.portal_bool(index, "open", tree, store).unwrap_or(true);
            if !node.visible || !authored_open {
                tree.park_layer(id).map_err(tree_error)?;
                self.portal_bindings.insert(id, PortalBinding::Parked);
                continue;
            }
            let stamp = self.live_portal_seat_stamp(tree, index);
            let prior = self.portal_bindings.get(&id);
            let owned = match prior {
                Some(PortalBinding::SeatRetired) => continue,
                Some(PortalBinding::Open { opening, policy }) => {
                    if stamp != Some(policy.seat.stamp()) {
                        tree.park_layer(id).map_err(tree_error)?;
                        self.portal_bindings.insert(id, PortalBinding::SeatRetired);
                        continue;
                    }
                    (tree.opening_id(id) == Some(*opening)).then_some((*opening, policy.as_ref()))
                }
                _ => None,
            };
            let Some(stamp) = stamp else {
                tree.park_layer(id).map_err(tree_error)?;
                continue;
            };
            let targets = self.portal_targets(index, tree, store)?;
            let Some(policy) = self.portal_policy(index, targets, stamp, tree, store)? else {
                tree.park_layer(id).map_err(tree_error)?;
                self.portal_bindings.insert(id, PortalBinding::Parked);
                continue;
            };
            let opening = if let Some((opening, prior)) = owned {
                if policy == *prior {
                    continue;
                } else if policy.can_update(prior) {
                    tree.update_presentation(
                        opening,
                        PresentationUpdate {
                            floating: (policy.floating != prior.floating)
                                .then_some(policy.floating),
                            initial_focus: (policy.initial_focus != prior.initial_focus)
                                .then_some(policy.initial_focus),
                            dismiss_on_escape: (policy.dismiss_on_escape
                                != prior.dismiss_on_escape)
                                .then_some(policy.dismiss_on_escape),
                            dismiss_on_backdrop: (policy.dismiss_on_backdrop
                                != prior.dismiss_on_backdrop)
                                .then_some(policy.dismiss_on_backdrop),
                            dismiss_on_blur: (policy.dismiss_on_blur != prior.dismiss_on_blur)
                                .then_some(policy.dismiss_on_blur),
                            dismiss_on_wheel: (policy.dismiss_on_wheel != prior.dismiss_on_wheel)
                                .then_some(policy.dismiss_on_wheel),
                            ..Default::default()
                        },
                    )
                    .map_err(tree_error)?;
                    opening
                } else {
                    tree.replace_presentation(opening, policy.request(id))
                        .map_err(tree_error)?
                }
            } else {
                if tree.layer_surface(id).is_some() {
                    // The owned opening can still be retained while its input route is inactive.
                    continue;
                }
                tree.open_presentation(policy.request(id))
                    .map_err(tree_error)?
            };
            match self.portal_bindings.entry(id).or_default() {
                PortalBinding::Open {
                    opening: recorded,
                    policy: previous,
                } => {
                    *recorded = opening;
                    **previous = policy;
                }
                state => {
                    *state = PortalBinding::Open {
                        opening,
                        policy: Box::new(policy),
                    };
                }
            }
        }
        Ok(())
    }

    pub(super) fn cancel_portal_exit(&mut self, tree: &mut UiTree, node: NodeId) {
        PortalBinding::cancel_exit(self.portal_bindings.get_mut(&node), tree, node);
    }

    fn live_portal_seat_stamp(&self, tree: &UiTree, index: usize) -> Option<SeatStamp> {
        let (seat, generation) = if let Some(role) = self.nodes[index].input_role.as_deref() {
            let seat = self
                .input_roles
                .iter()
                .find_map(|(name, seat)| (name == role).then_some(*seat))?;
            (seat, *self.role_generations.get(role)?)
        } else {
            (self.presentation_seat, self.presentation_seat_generation)
        };
        let stamp = tree.seat_stamp(seat);
        (tree.input_seat_generation(seat) == generation).then_some(stamp)
    }

    fn portal_targets(
        &self,
        index: usize,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<PortalTargets, BundleError> {
        let node = &self.nodes[index];
        let host_ref = self
            .directive(node, index, "@portal:to", tree, store)
            .ok_or_else(portal_error)?;
        let host = self.portal_target(node.node, host_ref, Endpoint::Host, tree)?;
        let anchor_prop = self
            .directive_property(node, "@anchor_to:")
            .or_else(|| self.directive_property(node, "@anchor_to:target"));
        let anchor = if let Some(prop) = anchor_prop {
            let name = self
                .evaluate_directive(prop, index, tree, store, |value| value.as_u64())
                .ok_or_else(portal_error)?;
            self.portal_target(node.node, (prop.instance, name), Endpoint::Anchor, tree)?
        } else {
            None
        };
        Ok(PortalTargets {
            host,
            anchor,
            anchored: anchor_prop.is_some(),
            owner: host_ref.0,
        })
    }

    fn portal_target(
        &self,
        root: NodeId,
        reference: (usize, u64),
        endpoint: Endpoint,
        tree: &UiTree,
    ) -> Result<Option<usize>, BundleError> {
        if let Some((index, target)) = self.find_handle(reference) {
            if endpoint == Endpoint::Host && !target.portal_host
                || tree.kind(target.node).is_some()
                    && !tree.same_interaction_mount(root, target.node)
            {
                return Err(portal_error());
            }
            return Ok(Some(index));
        }
        // The ROM still describes handles in currently unselected branches. Only a
        // declared endpoint may be absent, and a host must have a host directive.
        let (instance, hash) = reference;
        let frame = self.instances.get(instance).ok_or(rom::INVALID)?;
        let owner = self.rom.owners.get(&frame.owner).ok_or(rom::INVALID)?;
        let declared = owner.records.iter().enumerate().any(|(index, record)| {
            self.bundle
                .string(record.handle)
                .is_some_and(|name| blake3_64(name.as_bytes()) == hash)
                && record.tag == rom::NODE
                && (endpoint == Endpoint::Anchor || self.declared_portal_host(owner, index))
        });
        if declared {
            Ok(None)
        } else {
            Err(portal_error())
        }
    }

    fn declared_portal_host<'a>(&'a self, mut owner: &'a rom::Owner, mut node: usize) -> bool {
        // Component calls can forward their single root handle.
        for _ in 0..128 {
            let direct = |record: &rom::Record| {
                record.tag == rom::DIRECTIVE_ATTACHMENT
                    && self.bundle.string(record.symbol) == Some("portal_host")
            };
            if owner.children(node).any(|(index, record)| {
                direct(record)
                    || record.tag == rom::NODE_BODY
                        && owner.children(index).any(|(index, record)| {
                            record.tag == rom::DIRECTIVE
                                && owner.children(index).any(|(_, record)| direct(record))
                        })
            }) {
                return true;
            }
            let Some(record) = owner
                .records
                .get(node)
                .filter(|record| record.flags & rom::NODE_COMPONENT != 0)
            else {
                break;
            };
            let Some(callee) = owner
                .payload(record)
                .first()
                .and_then(|&id| u16::try_from(id).ok())
                .and_then(|id| self.rom.owners.get(&id))
            else {
                break;
            };
            let mut roots = callee
                .children(0)
                .filter(|(_, record)| record.tag == rom::COMPONENT_BODY)
                .flat_map(|(body, _)| callee.children(body))
                .filter(|(_, record)| record.tag == rom::NODE);
            let Some((index, _)) = roots.next().filter(|_| roots.next().is_none()) else {
                break;
            };
            owner = callee;
            node = index;
        }
        false
    }

    fn portal_policy(
        &self,
        index: usize,
        targets: PortalTargets,
        stamp: SeatStamp,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<Option<PortalPolicy>, BundleError> {
        let Some(host_index) = targets.host else {
            return Ok(None);
        };
        let host = &self.nodes[host_index];
        let surface = tree.interaction_root(host.node);
        let clip = if self
            .directive(host, host_index, "@portal_host:clip", tree, store)
            .is_some_and(|(_, hash)| hash == blake3_64(b"panel"))
        {
            PortalClip::Panel
        } else {
            PortalClip::Surface
        };
        let modal = if self
            .directive(host, host_index, "@portal_host:modal", tree, store)
            .is_some_and(|(_, hash)| hash == blake3_64(b"local"))
        {
            PortalModal::Local
        } else {
            PortalModal::Surface
        };
        let Some(host) = tree.capture_portal_host(surface, host.node, clip, modal) else {
            return Ok(None);
        };
        let anchor = targets.anchor.and_then(|index| {
            let node = self.nodes[index].node;
            tree.is_available(node)
                .then(|| tree.occupant_id(node))
                .flatten()
        });
        if targets.anchored && anchor.is_none() {
            return Ok(None);
        }
        let command = anchor
            .and_then(|anchor| tree.context_menu_command_context(surface, anchor.node))
            .filter(|context| context.seat() == stamp.seat);
        let floating = if let Some(anchor) = anchor {
            let node = &self.nodes[index];
            let mut option = |key| {
                self.directive(node, index, key, tree, store)
                    .map(|(_, hash)| hash)
            };
            let placement = anchor_placement(option("@anchor_to:placement"));
            let pipeline = collision_pipeline(option("@anchor_to:collision"))?
                .with_anchor_projection(
                    behind_policy(option("@anchor_to:behind")),
                    offscreen_policy(option("@anchor_to:offscreen")),
                );
            Some(FloatingSpec {
                pipeline,
                ..FloatingSpec::new(PlacementTarget::Anchor(anchor.node), placement)
            })
        } else {
            None
        };
        let (kind, initial_focus) = self.portal_layer(index, targets.owner, tree, store);
        let light = matches!(
            kind,
            LayerKind::Popover | LayerKind::Menu | LayerKind::HoverCard
        );
        Ok(Some(PortalPolicy {
            host,
            seat: tree.capture_presentation_seat(stamp.seat),
            anchor,
            floating,
            kind,
            initial_focus,
            dismiss_on_escape: self
                .portal_bool(index, "dismiss_on_escape", tree, store)
                .unwrap_or(light || kind == LayerKind::Modal),
            dismiss_on_backdrop: self
                .portal_bool(index, "dismiss_on_backdrop", tree, store)
                .unwrap_or(light || kind == LayerKind::Modal),
            dismiss_on_blur: self
                .portal_bool(index, "dismiss_on_blur", tree, store)
                .unwrap_or(light),
            dismiss_on_wheel: self
                .portal_bool(index, "dismiss_on_wheel", tree, store)
                .unwrap_or(false),
            command,
        }))
    }

    fn portal_bool(
        &self,
        index: usize,
        name: &str,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Option<bool> {
        let property = self.directive_property(&self.nodes[index], name)?;
        self.evaluate_directive(property, index, tree, store, |value| value.as_bool())
    }

    fn portal_layer(
        &self,
        index: usize,
        owner_frame: usize,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> (LayerKind, Option<NodeId>) {
        use super::anatomy::ModalPart;

        let node = &self.nodes[index];
        let explicit = self
            .directive(node, index, "@portal:layer", tree, store)
            .or_else(|| self.directive(node, index, "layer", tree, store))
            .map(|(_, hash)| layer_kind(hash));
        if let Some(kind) = explicit
            && kind != LayerKind::Modal
        {
            return (kind, None);
        }
        let owner_frame = self.instances[owner_frame].state_scope;
        let owner = &self.rom.owners[&self.instances[owner_frame].owner];
        let inferred = super::anatomy::modal_portal_part(
            &self.bundle,
            owner,
            &self.tags,
            node.part_name.as_deref(),
        );
        let in_owner =
            |index: usize| self.instances[self.nodes[index].instance].state_scope == owner_frame;
        if explicit.is_none() {
            let Some(ModalPart { always_modal, .. }) = inferred else {
                return (LayerKind::Persistent, None);
            };
            if !always_modal
                && std::iter::successors(node.parent, |&index| self.nodes[index].parent)
                    .skip_while(|&index| !in_owner(index))
                    .take_while(|&index| in_owner(index))
                    .last()
                    .is_some_and(|root| self.portal_bool(root, "modal", tree, store) == Some(false))
            {
                return (LayerKind::Popover, None);
            }
        }
        let focus_part = inferred
            .and_then(|part| part.focus_part)
            .or(explicit.map(|_| "safe_action"));
        let focus = focus_part.and_then(|focus_part| {
            self.nodes.iter().enumerate().find_map(|(index, part)| {
                ((in_owner(index) || explicit.is_some() && part.instance == node.instance)
                    && part.visible
                    && part.part_name.as_deref() == Some(focus_part)
                    && std::iter::successors(tree.parent(part.node), |&node| tree.parent(node))
                        .any(|id| id == node.node))
                .then_some(part.node)
            })
        });
        (LayerKind::Modal, focus)
    }

    pub(super) fn has_portal_exit(&self, tree: &UiTree) -> bool {
        self.portal_bindings
            .keys()
            .any(|&id| tree.pseudo_state(id).contains(PseudoState::EXITING))
    }
}

impl PortalBinding {
    pub(super) fn cancel_exit(binding: Option<&mut Self>, tree: &mut UiTree, root: NodeId) {
        if tree.layer_surface(root).is_none() {
            tree.cancel_exit(root);
        } else if let Some(Self::Open { opening, .. }) = binding
            && tree.retained_opening_id(root) == Some(*opening)
            && tree.pseudo_state(root).contains(PseudoState::EXITING)
        {
            if let Ok(reopened) = tree.reopen_presentation(*opening) {
                *opening = reopened;
            } else {
                let _ = tree.park_layer(root);
            }
        }
    }
}

fn portal_error() -> BundleError {
    mount_error("E310", "invalid lexical portal host or anchor")
}

fn layer_kind(hash: u64) -> LayerKind {
    match hash {
        hash if hash == blake3_64(b"modal") => LayerKind::Modal,
        hash if hash == blake3_64(b"popover") => LayerKind::Popover,
        hash if hash == blake3_64(b"tooltip") => LayerKind::Tooltip,
        hash if hash == blake3_64(b"hover_card") => LayerKind::HoverCard,
        hash if hash == blake3_64(b"menu") => LayerKind::Menu,
        _ => LayerKind::Persistent,
    }
}

fn anchor_placement(hash: Option<u64>) -> AnchorPlacement {
    const PLACEMENTS: [(&[u8], AnchorPlacement); 12] = [
        (b"top_start", AnchorPlacement::TopStart),
        (b"top", AnchorPlacement::Top),
        (b"top_end", AnchorPlacement::TopEnd),
        (b"bottom_start", AnchorPlacement::BottomStart),
        (b"bottom", AnchorPlacement::Bottom),
        (b"bottom_end", AnchorPlacement::BottomEnd),
        (b"start_start", AnchorPlacement::StartStart),
        (b"start", AnchorPlacement::Start),
        (b"start_end", AnchorPlacement::StartEnd),
        (b"end_start", AnchorPlacement::EndStart),
        (b"end", AnchorPlacement::End),
        (b"end_end", AnchorPlacement::EndEnd),
    ];
    PLACEMENTS
        .into_iter()
        .find_map(|(name, placement)| (hash == Some(blake3_64(name))).then_some(placement))
        .unwrap_or(AnchorPlacement::BottomStart)
}

fn collision_pipeline(collision: Option<u64>) -> Result<PlacementPipeline, BundleError> {
    let mut steps = SmallVec::<[PlacementStep; 2]>::new();
    let both = collision == Some(blake3_64(b"flip_shift"));
    if both || collision == Some(blake3_64(b"flip")) {
        steps.push(PlacementStep::Flip {
            cross_axis: false,
            fallback: FallbackStrategy::OppositeOnly,
        });
    }
    if both || collision == Some(blake3_64(b"shift")) {
        steps.push(PlacementStep::Shift {
            padding: 0.0,
            along_edge: true,
            normal_to_edge: true,
            limit_to_anchor: false,
        });
    }
    PlacementPipeline::try_from_steps(&steps).map_err(|_| rom::INVALID.into())
}

fn behind_policy(behind: Option<u64>) -> BehindPolicy {
    if behind == Some(blake3_64(b"clamp")) {
        BehindPolicy::Clamp
    } else {
        BehindPolicy::Hide
    }
}

fn offscreen_policy(offscreen: Option<u64>) -> OffscreenPolicy {
    match offscreen {
        Some(mode) if mode == blake3_64(b"hide") => OffscreenPolicy::Hide,
        Some(mode) if mode == blake3_64(b"clamp_rect") => OffscreenPolicy::ClampRect,
        Some(mode) if mode == blake3_64(b"clamp_ellipse") => OffscreenPolicy::ClampEllipse,
        _ => OffscreenPolicy::Visible,
    }
}
