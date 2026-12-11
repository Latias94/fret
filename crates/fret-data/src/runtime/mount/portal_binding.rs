//! Owns the opening credential and authored presentation policy for each portal.

use std::{collections::BTreeSet, sync::Arc};

use fret_core::{
    CommandContext, NodeId, OccupantId, PseudoState, SeatStamp, UiTree,
    behaviors::{
        FallbackStrategy, FloatingSpec, Layer, LayerKind, OpenPresentation, OpeningId,
        PlacementPipeline, PlacementStep, PlacementTarget, PortalClip, PortalHost, PortalModal,
        PresentationDestination, PresentationSeat, PresentationSource, PresentationUpdate,
    },
    layout::AnchorPlacement,
};
use fret_loader::blake3_64;
use fret_render::Rect;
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
    command: Option<Arc<CommandContext>>,
}

impl PortalPolicy {
    fn request(&self, node: NodeId) -> OpenPresentation<'_> {
        let layer = Layer::new(node, self.kind).with(|layer| {
            layer.initial_focus = self.initial_focus;
            layer.dismiss_on_escape = self.kind == LayerKind::Modal;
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
            let live = tree.opening_id(id);
            if !node.visible {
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
                    // Canceling an exit can reopen the same portal with a new credential.
                    live.filter(|current| {
                        current == opening
                            || current.root() == opening.root()
                                && tree.presentation_destination(id)
                                    == Some(PresentationDestination::PortalOverlayPlane {
                                        host: policy.host,
                                        seat: policy.seat,
                                    })
                    })
                    .map(|current| (current, policy.as_ref()))
                }
                _ => None,
            };
            // A host controller can take over presentation of the same retained content.
            if live.is_some() && owned.is_none() {
                continue;
            }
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
                    if let Some(PortalBinding::Open {
                        opening: recorded, ..
                    }) = self.portal_bindings.get_mut(&id)
                    {
                        *recorded = opening;
                    }
                    continue;
                } else if policy.can_update(prior) {
                    tree.update_presentation(
                        opening,
                        PresentationUpdate {
                            floating: (policy.floating != prior.floating)
                                .then_some(policy.floating),
                            initial_focus: (policy.initial_focus != prior.initial_focus)
                                .then_some(policy.initial_focus),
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
            let pipeline = collision_pipeline(option("@anchor_to:collision"))?;
            let projection =
                ProjectionPolicy::read(option("@anchor_to:behind"), option("@anchor_to:offscreen"));
            let Some(target) = projection.target(tree, surface, anchor.node) else {
                return Ok(None);
            };
            Some(FloatingSpec {
                pipeline,
                ..FloatingSpec::new(target, placement)
            })
        } else {
            None
        };
        let (kind, initial_focus) = self.portal_layer(index, targets.owner, tree, store);
        Ok(Some(PortalPolicy {
            host,
            seat: tree.capture_presentation_seat(stamp.seat),
            anchor,
            floating,
            kind,
            initial_focus,
            command,
        }))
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
        let owner_frame = self.instances[owner_frame].state_scope;
        let owner = &self.rom.owners[&self.instances[owner_frame].owner];
        let Some(ModalPart {
            always_modal,
            focus_part,
        }) = super::anatomy::modal_portal_part(
            &self.bundle,
            owner,
            &self.tags,
            node.part_name.as_deref(),
        )
        else {
            return (LayerKind::Persistent, None);
        };
        let in_owner =
            |index: usize| self.instances[self.nodes[index].instance].state_scope == owner_frame;
        let root = std::iter::successors(node.parent, |&index| self.nodes[index].parent)
            .skip_while(|&index| !in_owner(index))
            .take_while(|&index| in_owner(index))
            .last();
        if !always_modal
            && root.is_some_and(|root| {
                self.directive_property(&self.nodes[root], "modal")
                    .and_then(|prop| {
                        self.evaluate_directive(prop, root, tree, store, |value| value.as_bool())
                    })
                    == Some(false)
            })
        {
            return (LayerKind::Popover, None);
        }
        let focus = focus_part.and_then(|focus_part| {
            self.nodes.iter().enumerate().find_map(|(index, part)| {
                (in_owner(index)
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

fn portal_error() -> BundleError {
    mount_error("E310", "invalid lexical portal host or anchor")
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Offscreen {
    Visible,
    Hide,
    ClampRect,
    ClampEllipse,
}

struct ProjectionPolicy {
    clamp_behind: bool,
    offscreen: Offscreen,
}

impl ProjectionPolicy {
    fn read(behind: Option<u64>, offscreen: Option<u64>) -> Self {
        let offscreen = match offscreen {
            Some(mode) if mode == blake3_64(b"hide") => Offscreen::Hide,
            Some(mode) if mode == blake3_64(b"clamp_rect") => Offscreen::ClampRect,
            Some(mode) if mode == blake3_64(b"clamp_ellipse") => Offscreen::ClampEllipse,
            _ => Offscreen::Visible,
        };
        Self {
            clamp_behind: behind == Some(blake3_64(b"clamp")),
            offscreen,
        }
    }

    fn target(self, tree: &UiTree, surface: NodeId, anchor: NodeId) -> Option<PlacementTarget> {
        let node = PlacementTarget::Anchor(anchor);
        if !self.clamp_behind && self.offscreen == Offscreen::Visible {
            return Some(node);
        }
        let geometry = tree
            .local_bounds(anchor)
            .zip(tree.world_homography(anchor))
            .zip(tree.placement_viewport(surface));
        let Some(((bounds, projection), view)) = geometry else {
            return Some(node);
        };
        if view.width <= 0.0 || view.height <= 0.0 {
            return Some(node);
        }
        let shape_is_ellipse = self.offscreen == Offscreen::ClampEllipse;
        let visible = projection.bounds(Rect::new(0.0, 0.0, bounds.width, bounds.height));
        if let Some(rect) = visible {
            if self.offscreen == Offscreen::Hide {
                let outside = rect.x > view.x + view.width
                    || rect.x + rect.width < view.x
                    || rect.y > view.y + view.height
                    || rect.y + rect.height < view.y;
                return (!outside).then_some(node);
            }
            if self.offscreen == Offscreen::Visible {
                return Some(node);
            }
            let [x, y] = center(rect);
            let [cx, cy] = center(view);
            return Some(
                clamp_anchor(view, [x - cx, y - cy], shape_is_ellipse, false)
                    .map_or(node, PlacementTarget::Point),
            );
        }
        if !self.clamp_behind {
            return Some(node);
        }
        // Subtract the center in homogeneous space to retain the screen-side ray
        // when the reference plane lies behind the camera.
        let [[xx, xy, xw], [yx, yy, yw], [tx, ty, tw]] = projection.0.map(|v| v.map(f64::from));
        let [x, y] = [
            f64::from(bounds.width) * 0.5,
            f64::from(bounds.height) * 0.5,
        ];
        let [cx, cy] = center(view);
        let w = xw * x + yw * y + tw;
        let ray = [xx * x + yx * y + tx - cx * w, xy * x + yy * y + ty - cy * w];
        Some(clamp_anchor(view, ray, shape_is_ellipse, true).map_or(node, PlacementTarget::Point))
    }
}

fn clamp_anchor(view: Rect, [dx, dy]: [f64; 2], ellipse: bool, force: bool) -> Option<[f32; 2]> {
    let [cx, cy] = center(view);
    let x = dx / (f64::from(view.width) * 0.5);
    let y = dy / (f64::from(view.height) * 0.5);
    let length = if ellipse {
        x.hypot(y)
    } else {
        x.abs().max(y.abs())
    };
    if !length.is_finite() || length == 0.0 || length <= 1.0 && !force {
        return None;
    }
    Some([(cx + dx / length) as f32, (cy + dy / length) as f32])
}

fn center(rect: Rect) -> [f64; 2] {
    [
        f64::from(rect.x) + f64::from(rect.width) * 0.5,
        f64::from(rect.y) + f64::from(rect.height) * 0.5,
    ]
}
