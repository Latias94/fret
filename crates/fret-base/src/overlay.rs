use std::sync::Arc;

use fret_core::{
    CommandContext, NodeId, OccupantId, PointerId, SeatId, TreeError, UiTree,
    behaviors::{
        Layer, LayerKind, OpenPresentation, OpeningId, PlacementTarget, PortalSpec,
        PresentationDestination, PresentationSeat, PresentationSource, PresentationUpdate,
    },
    input::InputDeviceId,
};
use fret_render::Rect;
use rustc_hash::FxHashMap;

pub use fret_core::behaviors::{DismissAttempt, DismissReason};

/// Explicit outside-press interaction policy for managed overlays in `fret-base`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayDismissMode {
    /// Dismisses the overlay on outside press and swallows the click so underlying
    /// controls (such as a parent dialog's Close or Delete button) are not accidentally triggered.
    SwallowOutsidePress,
    /// Dismisses the overlay on outside press while allowing the same click to activate
    /// eligible controls underneath (non-modal popovers).
    ClickThroughOutsidePress,
}

/// Tracks accepted open state separately from the lifetime of its current presentation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlayOpenState {
    /// Accepted open value, which can remain true while presentation is unavailable.
    pub requested_open: bool,
    /// Whether the current layer is presented.
    pub presented: bool,
}

impl OverlayOpenState {
    /// Records the accepted open value. Closing also clears the presentation flag.
    pub fn set_requested_open(&mut self, open: bool) {
        self.requested_open = open;
        self.presented &= open;
    }

    /// Marks presentation when both the accepted value and anchor allow it.
    pub fn set_presented(&mut self, anchor_available: bool) {
        self.presented = self.requested_open && anchor_available;
    }

    /// Clears the presentation flag while preserving the accepted open value.
    pub fn retire(&mut self) {
        self.presented = false;
    }
}

/// Applies the shared Base policy for managed overlays before presenting or updating a layer.
pub(crate) fn apply_managed_layer_policy(layer: &mut Layer, mode: OverlayDismissMode) {
    layer.managed_dismissal = true;
    layer.click_through_dismiss = matches!(mode, OverlayDismissMode::ClickThroughOutsidePress);
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PendingDismiss {
    pub(crate) opening: OpeningId,
    pub(crate) attempt: Option<DismissAttempt>,
    attempt_delivered: bool,
    revision: u64,
    seat: PresentationSeat,
    writer_generation: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DismissalInvalidation {
    Stale,
    Blocked,
}

impl PendingDismiss {
    pub(crate) fn capture(
        tree: &UiTree,
        root: NodeId,
        seat: SeatId,
        writer_generation: u32,
    ) -> Option<Self> {
        Some(Self {
            opening: tree.opening_id(root)?,
            attempt: None,
            attempt_delivered: false,
            revision: tree.layer_dismissal_revision(root)?,
            seat: tree.capture_presentation_seat(seat),
            writer_generation,
        })
    }

    pub(crate) fn invalidation(
        self,
        tree: &UiTree,
        surface: NodeId,
        generation: u32,
    ) -> Option<DismissalInvalidation> {
        let root = self.opening.root().node;
        if tree.opening_id(root) != Some(self.opening)
            || tree.layer_surface(root) != Some(surface)
            || !tree.is_presentation_seat_live(self.seat)
            || self.writer_generation != generation
        {
            return Some(DismissalInvalidation::Stale);
        }
        if tree.layer_dismissal_revision(root) != Some(self.revision)
            || tree.layer_dismissal_blocked(surface, root)
        {
            return Some(DismissalInvalidation::Blocked);
        }
        self.unresolved_attempt()
            .filter(|&attempt| !tree.is_current_dismiss_attempt(attempt))
            .map(|_| DismissalInvalidation::Stale)
    }

    fn unresolved_attempt(self) -> Option<DismissAttempt> {
        self.attempt.filter(|_| !self.attempt_delivered)
    }

    pub(crate) fn delivered(mut self) -> Self {
        self.attempt_delivered = true;
        self
    }

    pub(crate) fn settle(
        self,
        tree: &mut UiTree,
        surface: NodeId,
        generation: u32,
        accept: bool,
    ) -> bool {
        let valid = accept && self.invalidation(tree, surface, generation).is_none();
        self.unresolved_attempt().map_or(valid, |attempt| {
            tree.resolve_managed_dismiss_attempt(attempt, valid) && valid
        })
    }
}

/// Reference used to position a controller-owned opening.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnchorSource {
    /// A retained node on the opening's surface.
    Node(NodeId),
    /// Fixed invocation point in placement coordinates.
    Point([f32; 2]),
    /// The current location of a physical pointer on the opening's surface.
    Pointer {
        /// Physical input device that owns the contact.
        device: InputDeviceId,
        /// Mouse or contact identifier on that device.
        pointer: PointerId,
    },
    /// A caret, selection, or host-supplied rectangle in placement coordinates.
    Rect(Rect),
}

impl AnchorSource {
    fn target(self, tree: &UiTree, surface: NodeId) -> Option<PlacementTarget> {
        match self {
            Self::Node(node) => tree.kind(node).map(|_| PlacementTarget::Anchor(node)),
            Self::Point(point) => Some(PlacementTarget::Point(point)),
            Self::Pointer { device, pointer } => tree
                .pointer_position_in_for_device(surface, device, pointer)
                .map(PlacementTarget::Point),
            Self::Rect(rect) => Some(PlacementTarget::Rect(rect)),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct FloatingRequest {
    pub(crate) surface: NodeId,
    pub(crate) seat: PresentationSeat,
    pub(crate) layer: Layer,
    pub(crate) command: Option<Arc<CommandContext>>,
    pub(crate) anchor: Option<AnchorSource>,
}

impl FloatingRequest {
    pub(crate) fn new(surface: NodeId, seat: PresentationSeat, layer: Layer) -> Self {
        Self {
            surface,
            seat,
            layer,
            command: None,
            anchor: None,
        }
    }
}

pub(crate) fn layer(root: NodeId, kind: LayerKind) -> Layer {
    Layer::new(root, kind)
}

#[derive(Debug)]
struct FloatingOpening {
    root: OccupantId,
    id: Option<OpeningId>,
    request: FloatingRequest,
    anchor_override: Option<AnchorSource>,
    surface_parent: Option<NodeId>,
    parent: Option<OpeningId>,
    portal: Option<PortalSpec>,
    retired: bool,
}

/// Owns the credentials for Base openings. Core owns their logical edges and retirement order.
#[derive(Debug, Default)]
pub(crate) struct FloatingTree {
    openings: FxHashMap<NodeId, FloatingOpening>,
    changed: Vec<FloatingRequest>,
}

impl FloatingTree {
    pub(crate) fn opening(&self, tree: &UiTree, root: NodeId) -> Option<OpeningId> {
        self.tracked(root)
            .filter(|id| tree.opening_id(root) == Some(*id))
    }

    pub(crate) fn tracked(&self, root: NodeId) -> Option<OpeningId> {
        self.openings.get(&root)?.id
    }

    pub(crate) fn expected_opening(&self, root: NodeId) -> Option<OpeningId> {
        let entry = self.openings.get(&root)?;
        (!entry.retired).then_some(entry.id).flatten()
    }

    pub(crate) fn command_context(&self, root: NodeId) -> Option<Arc<CommandContext>> {
        self.openings.get(&root)?.request.command.clone()
    }

    pub(crate) fn anchor_source(&self, root: NodeId) -> Option<AnchorSource> {
        self.openings.get(&root)?.request.anchor
    }

    pub(crate) fn previous_surface(&self, root: NodeId) -> Option<NodeId> {
        let entry = self.openings.get(&root)?;
        Some(
            entry
                .portal
                .as_ref()
                .map_or(entry.request.surface, |spec| spec.host.surface()),
        )
    }

    pub(crate) fn surface(&self, tree: &UiTree, root: NodeId, content: Option<NodeId>) -> NodeId {
        let surface = tree.interaction_root(root);
        let Some(entry) = content.and_then(|node| self.openings.get(&node)) else {
            return surface;
        };
        let previous = entry
            .portal
            .as_ref()
            .map_or(entry.request.surface, |spec| spec.host.surface());
        if content.is_some_and(|node| self.opening(tree, node).is_some()) {
            return previous;
        }
        if surface == previous
            && let Some(parent) = tree
                .parent(surface)
                .filter(|&parent| Some(parent) != entry.surface_parent)
        {
            return tree.interaction_root(parent);
        }
        surface
    }

    pub(crate) fn seat_for_request(
        &self,
        tree: &UiTree,
        root: NodeId,
        default: SeatId,
    ) -> PresentationSeat {
        self.openings
            .get(&root)
            .filter(|entry| !entry.retired && entry.root.is_live_in(tree))
            .map(|entry| entry.request.seat)
            .or_else(|| tree.controlled_portal(root).flatten().map(|spec| spec.seat))
            .unwrap_or_else(|| tree.capture_presentation_seat(default))
    }

    pub(crate) fn is_suspended(&self, tree: &UiTree, root: NodeId) -> bool {
        self.openings.get(&root).is_some_and(|entry| {
            !entry.retired
                && entry.id.is_none()
                && entry.root.is_live_in(tree)
                && tree.is_presentation_seat_live(entry.request.seat)
                && entry
                    .parent
                    .is_none_or(|parent| tree.opening_id(parent.root().node) == Some(parent))
        })
    }

    pub(crate) fn present(
        &mut self,
        tree: &mut UiTree,
        request: FloatingRequest,
    ) -> Result<OpeningId, TreeError> {
        let root = request.layer.root;
        let occupant = tree.occupant_id(root).ok_or(TreeError::MissingNode)?;
        if !tree.is_presentation_seat_live(request.seat) {
            return Err(TreeError::InvalidLayer);
        }
        let previous = self.openings.get(&root);
        let anchor_override = previous
            .filter(|entry| {
                !entry.retired && entry.root == occupant && entry.request.seat == request.seat
            })
            .and_then(|entry| entry.anchor_override);
        let declaration = tree.controlled_portal(root);
        let portal = declaration.flatten().cloned();
        if declaration == Some(None) {
            self.suspend(tree, occupant, request, anchor_override);
            return Err(TreeError::InvalidLayer);
        }
        let live = self.opening(tree, root);
        let mut layer = request.layer;
        let mut floating = None;
        let (destination, surface) = if let Some(spec) = &portal {
            if let Some(kind) = spec.kind {
                layer.kind = kind;
            }
            layer.initial_focus = spec.initial_focus.or(layer.initial_focus);
            layer.dismiss_on_escape = spec.dismiss_on_escape.unwrap_or(layer.dismiss_on_escape);
            layer.dismiss_on_backdrop = spec
                .dismiss_on_backdrop
                .unwrap_or(layer.dismiss_on_backdrop);
            layer.dismiss_on_blur = spec.dismiss_on_blur.unwrap_or(layer.dismiss_on_blur);
            layer.dismiss_on_wheel = spec.dismiss_on_wheel.unwrap_or(layer.dismiss_on_wheel);
            floating = spec.floating;
            if floating.is_some() {
                layer.placement = None;
                layer.placement_target = None;
            }
            (
                PresentationDestination::PortalOverlayPlane {
                    host: spec.host,
                    seat: request.seat,
                },
                spec.host.surface(),
            )
        } else {
            (
                PresentationDestination::Surface(request.surface),
                request.surface,
            )
        };
        if let Some(anchor) = anchor_override
            .or(request.anchor)
            .and_then(|anchor| anchor.target(tree, surface))
        {
            if let Some(floating) = &mut floating {
                floating.target = anchor;
            } else {
                layer.placement_target = Some(anchor);
            }
        }
        let command = request.command.as_ref().or_else(|| {
            portal.as_ref().and_then(|spec| {
                spec.command
                    .as_ref()
                    .filter(|command| command.seat() == request.seat.seat())
            })
        });
        let parent = layer
            .parent_layer
            .and_then(|node| tree.opening_id(node))
            .or_else(|| {
                if layer.anchor.is_none() && command.is_none() {
                    tree.containing_opening(surface, portal.as_ref()?.anchor?.node)
                } else {
                    None
                }
            });
        let typed = OpenPresentation {
            layer,
            destination,
            source: match (command, layer.anchor) {
                // A menu's value write may change its invoker's route before presentation.
                // The retained anchor can still open the menu without carrying that snapshot.
                (Some(command), Some(anchor)) if !command.is_valid_in(tree) => {
                    PresentationSource::Anchor(anchor)
                }
                (Some(command), _) => PresentationSource::CommandContext(Arc::clone(command)),
                (None, _) => PresentationSource::None,
            },
            floating,
            parent_opening: parent,
            seat: Some(request.seat),
        };
        let opening = if let Some(live) = live {
            let previous_command = previous.and_then(|entry| {
                entry.request.command.as_ref().or_else(|| {
                    entry.portal.as_ref().and_then(|spec| {
                        spec.command
                            .as_ref()
                            .filter(|command| command.seat() == entry.request.seat.seat())
                    })
                })
            });
            let current = tree
                .presentation_layer(live)
                .ok_or(TreeError::InvalidLayer)?;
            let current_parent = current.parent_layer.and_then(|node| tree.opening_id(node));
            if tree.presentation_destination(root) == Some(destination)
                && tree.presentation_seat(root) == Some(request.seat.stamp())
                && command == previous_command
                && current.kind == layer.kind
                && current.anchor == layer.anchor
                && current_parent == tree.resolved_presentation_parent(&typed)?
            {
                layer.parent_layer = current.parent_layer;
                tree.update_presentation(
                    live,
                    PresentationUpdate {
                        layer: Some(layer),
                        floating: Some(floating),
                        ..Default::default()
                    },
                )?;
                live
            } else {
                tree.replace_presentation(live, typed)?
            }
        } else {
            match tree.open_presentation(typed) {
                Ok(opening) => opening,
                Err(error) => {
                    if matches!(error, TreeError::MountOverlayLimit(_)) {
                        let _ = tree.park_layer(root);
                    }
                    return Err(error);
                }
            }
        };
        self.openings.insert(
            root,
            FloatingOpening {
                root: occupant,
                id: Some(opening),
                request,
                anchor_override,
                surface_parent: tree.parent(surface),
                parent: tree
                    .presentation_layer(opening)
                    .and_then(|layer| tree.opening_id(layer.parent_layer?)),
                portal,
                retired: false,
            },
        );
        Ok(opening)
    }

    fn suspend(
        &mut self,
        tree: &mut UiTree,
        occupant: OccupantId,
        request: FloatingRequest,
        anchor_override: Option<AnchorSource>,
    ) {
        let root = occupant.node;
        let parent = self
            .openings
            .get(&root)
            .filter(|entry| !entry.retired && entry.root == occupant)
            .and_then(|entry| entry.parent)
            .or_else(|| tree.opening_id(request.layer.parent_layer?));
        if self.opening(tree, root).is_some() || tree.layer_surface(root).is_none() {
            let _ = tree.park_layer(root);
        }
        self.openings.insert(
            root,
            FloatingOpening {
                root: occupant,
                id: None,
                surface_parent: tree.parent(request.surface),
                request,
                anchor_override,
                parent,
                portal: None,
                retired: false,
            },
        );
    }

    pub(crate) fn refresh(&mut self, tree: &mut UiTree) {
        let mut changed = std::mem::take(&mut self.changed);
        changed.extend(self.openings.iter().filter_map(|(&root, entry)| {
            let declared = tree.controlled_portal(root);
            let portal = declared.flatten();
            let moved_pointer = matches!(
                entry.anchor_override.or(entry.request.anchor),
                Some(AnchorSource::Pointer { .. })
            );
            let declaration_changed =
                entry.portal.as_ref() != portal || entry.id.is_none() && declared.is_none();
            (!entry.retired
                && entry.root.is_live_in(tree)
                && tree.is_presentation_seat_live(entry.request.seat)
                && (self.opening(tree, root).is_some()
                    || self.is_suspended(tree, root)
                    || entry.portal.is_some()
                        && declaration_changed
                        && entry.parent.is_none_or(|parent| {
                            tree.opening_id(parent.root().node) == Some(parent)
                        }))
                && (declaration_changed || moved_pointer && declared != Some(None)))
            .then(|| entry.request.clone())
        }));
        for request in changed.drain(..) {
            let _ = self.present(tree, request);
        }
        self.changed = changed;
    }

    pub(crate) fn update_layer(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        configure: impl FnOnce(&mut Layer),
    ) {
        let Some(entry) = self.openings.get(&root) else {
            return;
        };
        let mut request = entry.request.clone();
        configure(&mut request.layer);
        if request.layer != entry.request.layer {
            let _ = self.present(tree, request);
        }
    }

    pub(crate) fn forget(&mut self, root: NodeId) {
        self.openings.remove(&root);
    }

    pub(crate) fn park(&mut self, tree: &mut UiTree, root: NodeId) {
        let owned = self.opening(tree, root).is_some();
        if let Some(entry) = self.openings.get_mut(&root) {
            entry.retired = true;
        }
        if owned || tree.layer_surface(root).is_none() {
            let _ = tree.park_layer(root);
        }
    }

    pub(crate) fn retire(&mut self, tree: &mut UiTree, root: NodeId) -> bool {
        let live = self.opening(tree, root);
        if let Some(entry) = self.openings.get_mut(&root) {
            entry.retired = true;
        }
        live.is_some_and(|opening| tree.retire_presentation(opening))
    }

    pub(crate) fn close(&mut self, tree: &mut UiTree, root: NodeId) -> bool {
        let live = self.opening(tree, root);
        if let Some(entry) = self.openings.get_mut(&root) {
            entry.retired = true;
        }
        live.is_some_and(|opening| tree.close_presentation(opening))
    }

    pub(crate) fn unregister(&mut self, tree: &mut UiTree, root: NodeId) {
        if tree.retained_opening_id(root).is_none()
            || self.tracked(root) == tree.retained_opening_id(root)
        {
            tree.unregister_layer(root);
        }
        self.forget(root);
    }
}

impl crate::BaseRuntime {
    /// Returns the live opening credential for a controller's floating content.
    pub fn floating_opening(&self, tree: &UiTree, content: NodeId) -> Option<OpeningId> {
        self.floating.opening(tree, content)
    }

    /// Changes the positioning reference of a live controller opening in place.
    pub fn set_floating_anchor(
        &mut self,
        tree: &mut UiTree,
        opening: OpeningId,
        anchor: AnchorSource,
    ) -> bool {
        let root = opening.root().node;
        if self.floating.opening(tree, root) != Some(opening) {
            return false;
        }
        let Some(entry) = self.floating.openings.get_mut(&root) else {
            return false;
        };
        let Some(target) = tree
            .layer_surface(root)
            .and_then(|surface| anchor.target(tree, surface))
        else {
            return false;
        };
        let floating = entry.portal.as_ref().and_then(|spec| spec.floating);
        let update = match floating {
            Some(mut floating) => {
                floating.target = target;
                PresentationUpdate {
                    floating: Some(Some(floating)),
                    ..Default::default()
                }
            }
            None => PresentationUpdate {
                placement_target: Some(Some(target)),
                ..Default::default()
            },
        };
        if tree.update_presentation(opening, update).is_err() {
            return false;
        }
        entry.anchor_override = Some(anchor);
        true
    }
}
