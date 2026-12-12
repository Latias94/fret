use std::sync::Arc;

use fret_render::Color;
use smallvec::SmallVec;

use super::{
    DismissOpenBindings, DomainHit, Layer, LayerKind, LayerLinks, LayerStack, OpenLayer,
    OutsidePressPolicy, PortalHost, ReturnFocus, authored_within, portal,
};
use crate::behaviors::{
    FocusCause, Interaction, Placement, PlacementPipeline, PlacementSize, PlacementStatus,
    PlacementTarget,
};
use crate::layout::{AnchorPlacement, AnchorPlacementSpec, PlacementDependencies};
use crate::{
    CommandContext, DirtyFlags, NodeId, OccupantId, SeatId, SeatStamp, TreeError, TreeId, UiTree,
    lifecycle::{LayerClose, Transition},
    observe::InvalidationCause,
};

/// Credential issued for one live opening of a retained node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpeningId {
    root: OccupantId,
    generation: u64,
}

impl OpeningId {
    /// The occupant that owns this opening.
    pub fn root(self) -> OccupantId {
        self.root
    }

    /// The presentation generation allocated when the opening was committed.
    pub fn generation(self) -> u64 {
        self.generation
    }
}

/// Input seat credential issued by the tree that will present the opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PresentationSeat {
    tree: TreeId,
    stamp: SeatStamp,
}

impl PresentationSeat {
    /// The seat that owns the opening.
    pub fn seat(self) -> SeatId {
        self.stamp.seat
    }

    /// The captured seat and its retirement generation.
    pub fn stamp(self) -> SeatStamp {
        self.stamp
    }

    /// The tree that issued this credential.
    pub fn tree(self) -> TreeId {
        self.tree
    }
}

/// Where a layer presents its content and which plane it uses for placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentationDestination {
    /// An ordinary layer on the specified surface.
    Surface(NodeId),
    /// A retained portal positioned in its panel's local coordinates.
    PortalPanel {
        /// Admitted panel and its clipping and modal policies.
        host: PortalHost,
        /// Input seat that owns the opening.
        seat: PresentationSeat,
    },
    /// A declarative portal positioned against the surface after solving in its host's overlay plane.
    PortalOverlayPlane {
        /// Admitted panel supplying the overlay's layout space.
        host: PortalHost,
        /// Input seat that owns the opening.
        seat: PresentationSeat,
    },
}

/// Invocation authority for an opening. The geometric reference can be configured separately.
#[derive(Clone, Debug, Default)]
pub enum PresentationSource<'a> {
    /// Use the layer's configured opener, if any.
    #[default]
    None,
    /// Invoke from a retained node.
    Anchor(NodeId),
    /// Use an already captured command route.
    CommandContext(Arc<CommandContext>),
    /// Invoke from a live panel-local domain hit.
    DomainHit(&'a DomainHit),
}

/// Geometry and measurement policy for an independently placed layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloatingSpec {
    /// Retained node or virtual reference in the destination's placement coordinates.
    pub target: PlacementTarget,
    /// Preferred logical attachment.
    pub placement: AnchorPlacement,
    /// Collision, margin, reference offset, sizing, arrow, and visibility stages.
    pub pipeline: PlacementPipeline,
    /// Allow one constrained solve after natural measurement selects the attachment.
    pub allow_fit_remeasure: bool,
}

impl FloatingSpec {
    /// Starts with one layout solve and the requested logical attachment.
    pub fn new(target: PlacementTarget, placement: AnchorPlacement) -> Self {
        Self {
            target,
            placement,
            pipeline: PlacementPipeline::default(),
            allow_fit_remeasure: false,
        }
    }

    fn from_anchor(spec: AnchorPlacementSpec) -> Self {
        Self {
            pipeline: PlacementPipeline::from_anchor_spec(spec),
            ..Self::new(PlacementTarget::Anchor(spec.target), spec.placement)
        }
    }
}

/// Complete description of a new presentation.
#[derive(Clone, Debug)]
pub struct OpenPresentation<'a> {
    /// Retained root, presentation kind and policy.
    pub layer: Layer,
    /// Destination and coordinate plane.
    pub destination: PresentationDestination,
    /// Invocation authority.
    pub source: PresentationSource<'a>,
    /// Optional independent floating geometry.
    pub floating: Option<FloatingSpec>,
    /// Optional credential of the intended parent opening.
    pub parent_opening: Option<OpeningId>,
    /// Explicit input seat for a surface opening. Portal destinations carry their own seat.
    pub seat: Option<PresentationSeat>,
}

impl OpenPresentation<'_> {
    /// Opens a layer on a surface.
    pub fn surface(surface: NodeId, layer: Layer) -> Self {
        Self::new(PresentationDestination::Surface(surface), layer)
    }

    /// Opens a portal using panel-local placement.
    pub fn portal_panel(host: PortalHost, layer: Layer, seat: PresentationSeat) -> Self {
        Self::new(PresentationDestination::PortalPanel { host, seat }, layer)
    }

    /// Opens a declarative portal. By default it settles after one layout solve.
    pub fn portal_overlay(host: PortalHost, layer: Layer, seat: PresentationSeat) -> Self {
        Self::new(
            PresentationDestination::PortalOverlayPlane { host, seat },
            layer,
        )
    }

    fn new(destination: PresentationDestination, layer: Layer) -> Self {
        Self {
            layer,
            destination,
            source: PresentationSource::None,
            floating: None,
            parent_opening: None,
            seat: None,
        }
    }
}

/// Changes geometry and visual or interaction policy within an existing opening.
/// Use [`UiTree::replace_presentation`] to change its destination or invocation authority.
#[derive(Clone, Copy, Debug, Default)]
pub struct PresentationUpdate {
    /// Bulk layer configuration. The root, kind, opener and parent must match the opening.
    pub layer: Option<Layer>,
    /// Replaces or clears custom floating geometry.
    pub floating: Option<Option<FloatingSpec>>,
    /// Replaces or clears the legacy positioning rule.
    pub placement: Option<Option<Placement>>,
    /// Replaces or clears the legacy placement reference.
    pub placement_target: Option<Option<PlacementTarget>>,
    /// Changes measurement constraint flags.
    pub placement_size: Option<PlacementSize>,
    /// Hides the presentation when the reference detaches.
    pub hide_when_detached: Option<bool>,
    /// Controls menu occlusion and trapping.
    pub occlude: Option<bool>,
    /// Preserves hover while travelling from opener to popup.
    pub safe_corridor: Option<bool>,
    /// Allows a menu's invoking control to toggle its opening.
    pub toggle_opener: Option<bool>,
    /// Color of a modal scrim.
    pub scrim_color: Option<Color>,
    /// Modal backdrop blur radius.
    pub backdrop_blur: Option<f32>,
    /// Multiplier for modal scrim opacity.
    pub scrim_opacity: Option<f32>,
    /// Allows Escape dismissal.
    pub dismiss_on_escape: Option<bool>,
    /// Allows outside-press dismissal.
    pub dismiss_on_backdrop: Option<bool>,
    /// Allows dismissal on window blur.
    pub dismiss_on_blur: Option<bool>,
    /// Determines which pointer phase can request dismissal.
    pub outside_press: Option<OutsidePressPolicy>,
    /// Allows dismissal by outside wheel input.
    pub dismiss_on_wheel: Option<bool>,
    /// Allows dismissal when focus leaves the layer.
    pub dismiss_on_focus_outside: Option<bool>,
    /// Requires host settlement of a non-modal dismissal.
    pub managed_dismissal: Option<bool>,
    /// Replaces or clears the authored `open` binding owner for dismissal.
    pub dismiss_open_target: Option<Option<NodeId>>,
    /// Allows an outside dismissal press to reach eligible content below.
    pub click_through_dismiss: Option<bool>,
    /// Replaces or clears the initial focus target.
    pub initial_focus: Option<Option<NodeId>>,
    /// Searches for authored autofocus targets when settling the opening.
    pub auto_focus: Option<bool>,
    /// Allows a modal's root to receive initial focus when needed.
    pub initial_focus_or_root: Option<bool>,
    /// Prefers the invoker on focus recovery.
    pub prefer_anchor_focus_on_close: Option<bool>,
    /// Blocks shortcuts outside the layer's scope.
    pub block_shortcuts: Option<bool>,
    /// Hides the retained content on close.
    pub hide_on_close: Option<bool>,
}

impl PresentationUpdate {
    fn apply(self, old: Layer) -> Layer {
        let mut next = self.layer.unwrap_or(old);
        macro_rules! apply {
            ($($field:ident),+ $(,)?) => { $(
                next.$field = self.$field.unwrap_or(next.$field);
            )+ };
        }
        apply!(
            placement,
            placement_target,
            placement_size,
            hide_when_detached,
            occlude,
            safe_corridor,
            toggle_opener,
            scrim_color,
            backdrop_blur,
            scrim_opacity,
            dismiss_on_escape,
            dismiss_on_backdrop,
            dismiss_on_blur,
            outside_press,
            dismiss_on_wheel,
            dismiss_on_focus_outside,
            managed_dismissal,
            dismiss_open_target,
            click_through_dismiss,
            initial_focus,
            auto_focus,
            initial_focus_or_root,
            prefer_anchor_focus_on_close,
            block_shortcuts,
            hide_on_close,
        );
        next
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryPoint {
    Typed,
    Legacy,
    LegacyOverlay,
    Restore,
}

struct OpeningRequest {
    layer: Layer,
    surface: NodeId,
    portal: Option<portal::Presentation>,
    floating: Option<FloatingSpec>,
    seat: Option<SeatStamp>,
    command: Option<Arc<CommandContext>>,
    retained_opener: Option<OccupantId>,
    entry_point: EntryPoint,
}

struct PreparedOpening {
    request: OpeningRequest,
    root: OccupantId,
    logical_opener: Option<OccupantId>,
    dismiss_open_bindings: DismissOpenBindings,
    mount: Option<NodeId>,
    modal_panel: Option<NodeId>,
    menu_group: NodeId,
    close: SmallVec<[NodeId; 4]>,
    keep_visible: Option<NodeId>,
    sibling: Option<NodeId>,
    reopening: bool,
}

impl UiTree {
    /// Captures a seat credential for opening presentations on this tree.
    pub fn capture_presentation_seat(&self, seat: SeatId) -> PresentationSeat {
        PresentationSeat {
            tree: self.id(),
            stamp: self.seat_stamp(seat),
        }
    }

    /// Checks the issuing tree and seat retirement generation.
    pub fn is_presentation_seat_live(&self, seat: PresentationSeat) -> bool {
        seat.tree() == self.id() && self.is_seat_stamp_live(seat.stamp())
    }

    /// The credential of the current live opening, if the root is presented.
    pub fn opening_id(&self, root: NodeId) -> Option<OpeningId> {
        Some(OpeningId {
            root: self.occupant_id(root)?,
            generation: self.layer_open_generation(root)?,
        })
    }

    /// The registered opening, including an exit which no longer accepts live input.
    pub fn retained_opening_id(&self, root: NodeId) -> Option<OpeningId> {
        let surface = self.layer_surface(root)?;
        let scope = self.scope_tree.presentation_scope(root)?;
        let occupant = self.occupant_id(root)?;
        (scope.occupant == occupant.epoch && scope.surface_root == Some(surface)).then_some(
            OpeningId {
                root: occupant,
                generation: scope.opening_generation,
            },
        )
    }

    /// The coordinate plane and portal host of a live opening.
    pub fn presentation_destination(&self, root: NodeId) -> Option<PresentationDestination> {
        self.opening_id(root)?;
        let entry = self.layers.open_layer(root)?;
        let seat = || {
            Some(PresentationSeat {
                tree: self.id(),
                stamp: entry.seat?,
            })
        };
        Some(match self.layers.portals.get(&root) {
            Some(portal) if portal.overlay => PresentationDestination::PortalOverlayPlane {
                host: portal.host,
                seat: seat()?,
            },
            Some(portal) => PresentationDestination::PortalPanel {
                host: portal.host,
                seat: seat()?,
            },
            None => PresentationDestination::Surface(entry.surface),
        })
    }

    /// The input seat captured for a live opening, when one owns it.
    pub fn presentation_seat(&self, root: NodeId) -> Option<SeatStamp> {
        self.opening_id(root)?;
        self.layers
            .open_layer(root)?
            .seat
            .filter(|&seat| self.is_seat_stamp_live(seat))
    }

    /// The opening that contains this node on the given surface.
    pub fn containing_opening(&self, surface: NodeId, node: NodeId) -> Option<OpeningId> {
        let scope = self.routed_layer_scope(surface, node)?;
        self.opening_id(scope.node)
    }

    /// Reads interaction and geometry policy for this live opening.
    pub fn presentation_layer(&self, opening: OpeningId) -> Option<Layer> {
        self.layers.layer(self.require_opening(opening).ok()?)
    }

    /// Validates and opens a layer atomically, returning its live opening credential.
    pub fn open_presentation(
        &mut self,
        request: OpenPresentation<'_>,
    ) -> Result<OpeningId, TreeError> {
        let request = self.presentation_request(request, EntryPoint::Typed)?;
        self.submit_opening(request, None)
    }

    /// Atomically replaces a live opening. A failed request leaves the old opening intact.
    pub fn replace_presentation(
        &mut self,
        opening: OpeningId,
        request: OpenPresentation<'_>,
    ) -> Result<OpeningId, TreeError> {
        let root = self.require_opening(opening)?;
        let request = self.presentation_request(request, EntryPoint::Typed)?;
        self.submit_opening(request, Some(root))
    }

    /// Reverses an exit using its retained opening credential and returns the new credential.
    pub fn reopen_presentation(&mut self, opening: OpeningId) -> Result<OpeningId, TreeError> {
        let root = opening.root.node;
        if self.retained_opening_id(root) != Some(opening) || !self.layer_is_retiring(root) {
            return Err(TreeError::InvalidLayer);
        }
        let entry = self
            .layers
            .open_layer(root)
            .ok_or(TreeError::InvalidLayer)?;
        self.reopen_exiting_layer(entry.surface, entry.layer)
    }

    /// Closes this opening immediately. A stale credential leaves the current opening intact.
    #[must_use]
    pub fn close_presentation(&mut self, opening: OpeningId) -> bool {
        self.require_opening(opening)
            .is_ok_and(|root| self.close_layer(root))
    }

    /// Starts this opening's exit. A stale credential leaves the current opening intact.
    #[must_use]
    pub fn retire_presentation(&mut self, opening: OpeningId) -> bool {
        self.require_opening(opening)
            .is_ok_and(|root| self.retire_layer(root))
    }

    /// Reconfigures a live opening while preserving its credential, host, seat and command route.
    pub fn update_presentation(
        &mut self,
        opening: OpeningId,
        update: PresentationUpdate,
    ) -> Result<(), TreeError> {
        let root = self.require_opening(opening)?;
        let entry = self
            .layers
            .open_layer(root)
            .ok_or(TreeError::InvalidLayer)?;
        let layer = update.apply(entry.layer);
        let floating = update.floating.unwrap_or(entry.floating);
        self.apply_presentation_update(root, layer, floating, false, false)
    }

    /// Opens a layer and saves each affected seat's focus and input surface.
    /// The controller must close an active managed sibling before opening a submenu.
    pub fn open_layer(&mut self, surface: NodeId, layer: Layer) -> Result<(), TreeError> {
        let mut request = OpenPresentation::surface(surface, layer);
        request.seat = self
            .current_input_seat()
            .map(|seat| self.capture_presentation_seat(seat));
        self.open_legacy_presentation(request, false)
    }

    /// Opens on behalf of an explicit seat, even when that seat has no focus.
    pub fn open_layer_for_seat(
        &mut self,
        surface: NodeId,
        layer: Layer,
        seat: SeatId,
    ) -> Result<(), TreeError> {
        let mut request = OpenPresentation::surface(surface, layer);
        request.seat = Some(self.capture_presentation_seat(seat));
        self.open_legacy_presentation(request, false)
    }

    /// Opens a layer using a previously captured invocation, such as a context-menu trigger.
    pub fn open_layer_with_command_context(
        &mut self,
        surface: NodeId,
        layer: Layer,
        opener: Arc<CommandContext>,
    ) -> Result<(), TreeError> {
        let mut request = OpenPresentation::surface(surface, layer);
        request.source = PresentationSource::CommandContext(opener);
        self.open_legacy_presentation(request, false)
    }

    /// Opens an overlay on a portal host's content box for the primary seat.
    pub fn open_portal_overlay(
        &mut self,
        host: PortalHost,
        layer: Layer,
        anchor: Option<AnchorPlacementSpec>,
    ) -> Result<(), TreeError> {
        self.open_portal_overlay_for_seat(host, layer, anchor, SeatId::PRIMARY)
    }

    /// Opens a declarative overlay for the specified seat using single-pass placement.
    pub fn open_portal_overlay_for_seat(
        &mut self,
        host: PortalHost,
        layer: Layer,
        anchor: Option<AnchorPlacementSpec>,
        seat: SeatId,
    ) -> Result<(), TreeError> {
        let mut request =
            OpenPresentation::portal_overlay(host, layer, self.capture_presentation_seat(seat));
        request.floating = anchor.map(FloatingSpec::from_anchor);
        self.open_legacy_presentation(request, true)
    }

    /// Applies or clears an anchor on an open portal, using its declarative overlay plane.
    pub fn set_anchor_placement(
        &mut self,
        root: NodeId,
        anchor: Option<AnchorPlacementSpec>,
    ) -> Result<(), TreeError> {
        let entry = self
            .layers
            .open_layer(root)
            .ok_or(TreeError::InvalidLayer)?;
        if !self.layers.portals.contains_key(&root) {
            return Err(TreeError::InvalidLayer);
        }
        let layer = entry.layer.with(|layer| {
            layer.placement = None;
            layer.placement_target = None;
        });
        self.apply_presentation_update(
            root,
            layer,
            anchor.map(FloatingSpec::from_anchor),
            true,
            false,
        )
    }

    /// Reconfigures a live layer without replacing it. Returns `false` when there is no matching
    /// opening to update, including when a change of surface, kind or parent requires reopening.
    pub fn update_open_layer(
        &mut self,
        surface: NodeId,
        mut layer: Layer,
    ) -> Result<bool, TreeError> {
        let root = layer.root;
        let Some(entry) = self.layers.open_layer(root).filter(|entry| {
            entry.surface == surface
                && entry.layer.kind == layer.kind
                && layer
                    .parent_layer
                    .is_none_or(|parent| entry.layer.parent_layer == Some(parent))
        }) else {
            return Ok(false);
        };
        layer.parent_layer = entry.layer.parent_layer;
        if self.layers.portals.contains_key(&root) {
            layer.anchor = layer.anchor.or(entry.layer.anchor);
        }
        self.apply_presentation_update(root, layer, entry.floating, false, true)?;
        Ok(true)
    }

    pub(super) fn open_legacy_presentation(
        &mut self,
        request: OpenPresentation<'_>,
        overlay: bool,
    ) -> Result<(), TreeError> {
        let entry_point = if overlay {
            EntryPoint::LegacyOverlay
        } else {
            EntryPoint::Legacy
        };
        let request = self.presentation_request(request, entry_point)?;
        self.submit_opening(request, None).map(|_| ())
    }

    pub(in crate::behaviors) fn reopen_exiting_layer(
        &mut self,
        surface: NodeId,
        layer: Layer,
    ) -> Result<OpeningId, TreeError> {
        let entry = self
            .layers
            .open_layer(layer.root)
            .ok_or(TreeError::InvalidLayer)?;
        let request = OpeningRequest {
            layer,
            surface,
            portal: self.layers.portals.get(&layer.root).cloned(),
            floating: entry.floating,
            seat: entry.seat,
            command: entry.command_opener.clone(),
            retained_opener: self.stored_layer_opener(layer.root),
            entry_point: EntryPoint::Restore,
        };
        self.submit_opening(request, None)
    }

    fn require_opening(&self, opening: OpeningId) -> Result<NodeId, TreeError> {
        let node = opening.root.node;
        (self.opening_id(node) == Some(opening))
            .then_some(node)
            .ok_or(TreeError::InvalidLayer)
    }

    fn presentation_request(
        &self,
        request: OpenPresentation<'_>,
        entry_point: EntryPoint,
    ) -> Result<OpeningRequest, TreeError> {
        let OpenPresentation {
            mut layer,
            destination,
            source,
            floating,
            parent_opening,
            seat,
        } = request;
        if let Some(parent) = parent_opening {
            let parent = self.require_opening(parent)?;
            if layer.parent_layer.is_some_and(|author| author != parent) {
                return Err(TreeError::InvalidLayer);
            }
            layer.parent_layer = Some(parent);
        }
        let (surface, portal, seat) = match destination {
            PresentationDestination::Surface(surface) => (surface, None, seat),
            PresentationDestination::PortalPanel { host, seat: owner }
            | PresentationDestination::PortalOverlayPlane { host, seat: owner } => {
                if seat.is_some_and(|stamp| stamp != owner) {
                    return Err(TreeError::InvalidLayer);
                }
                let overlay = matches!(
                    destination,
                    PresentationDestination::PortalOverlayPlane { .. }
                );
                (
                    host.surface(),
                    Some(portal::Presentation::new(host, overlay)),
                    Some(owner),
                )
            }
        };
        if seat.is_some_and(|seat| !self.is_presentation_seat_live(seat)) {
            return Err(TreeError::InvalidLayer);
        }
        let seat = seat.map(PresentationSeat::stamp);
        let mut portal = portal;
        let command = match source {
            PresentationSource::None => None,
            PresentationSource::Anchor(anchor) => {
                layer.anchor = Some(anchor);
                if let Some(portal) = &mut portal {
                    portal.opener = Some(self.occupant_id(anchor).ok_or(TreeError::InvalidLayer)?);
                }
                None
            }
            PresentationSource::CommandContext(command) => {
                if let Some(portal) = &mut portal {
                    portal.explicit_command = true;
                }
                Some(command)
            }
            PresentationSource::DomainHit(hit) => {
                let portal = portal.as_mut().ok_or(TreeError::InvalidLayer)?;
                layer.anchor = Some(hit.admitted_canvas(self, portal.host)?);
                portal.hit = Some(hit.clone());
                None
            }
        };
        if let Some(portal) = &mut portal {
            // Legacy portal callers provide a source independently of the Layer configuration.
            if entry_point == EntryPoint::Legacy {
                layer.anchor = portal
                    .opener
                    .map(|opener| opener.node)
                    .or_else(|| portal.hit.as_ref().and(layer.anchor));
            }
            if entry_point == EntryPoint::LegacyOverlay {
                layer.anchor = None;
            }
        }
        Ok(OpeningRequest {
            layer,
            surface,
            portal,
            floating,
            seat,
            command,
            retained_opener: None,
            entry_point,
        })
    }

    /// Resolves the logical parent that a typed request would acquire when opened.
    pub fn resolved_presentation_parent(
        &self,
        request: &OpenPresentation<'_>,
    ) -> Result<Option<OpeningId>, TreeError> {
        let mut request = self.presentation_request(request.clone(), EntryPoint::Typed)?;
        self.resolve_opening_route(&mut request)?;
        Ok(request
            .layer
            .parent_layer
            .and_then(|root| self.opening_id(root)))
    }

    fn resolve_opening_route(
        &self,
        request: &mut OpeningRequest,
    ) -> Result<Option<OccupantId>, TreeError> {
        let root = request.layer.root;
        let mount = self.layer_mount_owner(request.layer);
        if request.command.is_none() {
            request.command = self
                .layers
                .next_command_openers
                .get(&root)
                .filter(|(target, _)| target.is_live_in(self))
                .map(|(_, command)| Arc::clone(command));
            if request.command.is_some()
                && let Some(portal) = &mut request.portal
            {
                portal.explicit_command = true;
            }
        }
        if request.command.is_none()
            && request.entry_point != EntryPoint::Restore
            && let Some(portal) = &request.portal
            && let Some(anchor) = request.layer.anchor
        {
            let seat = request.seat.ok_or(TreeError::InvalidLayer)?.seat;
            let mut context = self
                .capture_command_context(request.surface, seat, Some(anchor))
                .ok_or(TreeError::InvalidLayer)?;
            if let Some(hit) = &portal.hit {
                context.set_domain_hit(self, hit.clone());
            }
            request.command = Some(Arc::new(context));
        }
        let opener = if let Some(command) = &request.command {
            let target = command.target();
            if command.surface_origin() != self.surface_origin(request.surface)
                || !command.is_valid_in(self)
                || request.seat.is_some_and(|seat| seat.seat != command.seat())
                || self.is_lexically_within(target, root)
                || mount.is_some_and(|owner| self.mount_scope(target) != Some(owner))
            {
                return Err(TreeError::InvalidLayer);
            }
            request.seat = Some(self.seat_stamp(command.seat()));
            Some(
                command
                    .target_occupant(self)
                    .ok_or(TreeError::InvalidLayer)?,
            )
        } else if request.entry_point == EntryPoint::Restore {
            request.retained_opener
        } else {
            Self::overlay_anchor(request.layer)
                .map(|anchor| self.occupant_id(anchor).ok_or(TreeError::InvalidLayer))
                .transpose()?
        };
        let (layer, logical_opener) = self.resolve_layer_opening(
            request.surface,
            request.layer,
            opener,
            request.portal.is_some(),
        )?;
        request.layer = layer;
        Ok(logical_opener)
    }

    fn submit_opening(
        &mut self,
        mut request: OpeningRequest,
        replacing: Option<NodeId>,
    ) -> Result<OpeningId, TreeError> {
        let root = request.layer.root;
        if replacing.is_some_and(|old| old != root && self.layers.contains(root)) {
            return Err(TreeError::InvalidLayer);
        }
        let logical_opener = self.resolve_opening_route(&mut request)?;
        let layer = request.layer;
        let mount = self.layer_mount_owner(layer);
        if let Some(entry) = self.layers.open_layer(root)
            && replacing != Some(root)
            && !self.layer_is_retiring(root)
        {
            let opening = self.opening_id(root).ok_or(TreeError::InvalidLayer)?;
            let same_layer = request.surface == entry.surface && request.layer == entry.layer;
            let same_portal = self.layers.portals.get(&root) == request.portal.as_ref();
            let same_seat = entry.seat == request.seat;
            if !same_layer || !same_portal || !same_seat {
                return Err(TreeError::InvalidLayer);
            }
            if request.entry_point == EntryPoint::LegacyOverlay {
                self.apply_presentation_update(root, layer, request.floating, false, false)?;
            } else if request.floating != entry.floating
                || request.entry_point == EntryPoint::Typed
                    && (entry.command_opener != request.command
                        || self.stored_layer_opener(root) != logical_opener)
            {
                return Err(TreeError::InvalidLayer);
            }
            return Ok(opening);
        }
        let prepared = self.prepare_opening(request, replacing, logical_opener, mount)?;
        Ok(self.commit_opening(prepared))
    }

    fn prepare_opening(
        &mut self,
        request: OpeningRequest,
        replacing: Option<NodeId>,
        logical_opener: Option<OccupantId>,
        mount: Option<NodeId>,
    ) -> Result<PreparedOpening, TreeError> {
        let layer = request.layer;
        let id = layer.root;
        let root = self.occupant_id(id).ok_or(TreeError::MissingNode)?;
        if !self.interaction_mount_live(id) {
            return Err(TreeError::MountRetired);
        }
        if self
            .parent(id)
            .is_some_and(|parent| self.is_exiting_snapshot(parent))
            || request.portal.is_none()
                && !self.surface_admits_layer_mount(request.surface, id, mount)
        {
            return Err(TreeError::InvalidLayer);
        }
        let opener = logical_opener.map(|opener| opener.node);
        self.validate_layer_geometry(
            request.surface,
            layer,
            request.floating,
            request.portal.as_ref(),
            logical_opener,
        )?;
        if let Some(portal) = &request.portal {
            self.validate_portal_opening(portal, layer, request.floating, opener)?;
        }
        if request
            .seat
            .is_some_and(|seat| !self.is_seat_stamp_live(seat))
            || logical_opener.is_some_and(|opener| !opener.is_live_in(self))
        {
            return Err(TreeError::InvalidLayer);
        }
        let dismiss_open_bindings = if request.entry_point == EntryPoint::Restore {
            self.layers
                .open_layer(id)
                .map_or_else(DismissOpenBindings::default, |entry| {
                    entry.dismiss_open_bindings
                })
        } else {
            self.capture_dismiss_open_bindings(layer, mount)?
        };
        let reopening = self.layer_is_retiring(id) && self.layers.contains(id);
        let menu_group = layer
            .parent_layer
            .filter(|_| layer.kind == LayerKind::Menu)
            .and_then(|parent| self.layers.menu_group(parent))
            .unwrap_or(id);
        let mut close =
            self.layers_to_close(|_, root| Some(root) == replacing || reopening && root == id);
        let mut sibling = (menu_group != id)
            .then_some(layer.parent_layer)
            .flatten()
            .and_then(|parent| {
                self.layers
                    .paint_order_in(request.surface)
                    .find(|candidate| {
                        candidate.kind == LayerKind::Menu
                            && candidate.parent_layer == Some(parent)
                            && candidate.root != id
                            && !close.contains(&candidate.root)
                            && !self.layer_is_retiring(candidate.root)
                    })
            });
        if sibling.is_some_and(Layer::needs_dismiss_receipt) {
            return Err(TreeError::InvalidLayer);
        }
        let evicted = self.layers_to_close(|_, root| {
            close.contains(&root) || sibling.is_some_and(|sibling| sibling.root == root)
        });
        let removed = |node| {
            evicted
                .iter()
                .any(|&root| self.surface_ancestors(node).any(|id| id == root))
        };
        let dependencies = LayerStack::dependencies(
            request.surface,
            layer,
            request.floating,
            request.portal.as_ref(),
            mount,
        );
        if dependencies
            .nodes()
            .chain(
                [opener, layer.anchor, layer.parent_layer]
                    .into_iter()
                    .flatten(),
            )
            .any(removed)
            || evicted
                .iter()
                .any(|&root| root != id && authored_within(self, id, root))
        {
            return Err(TreeError::InvalidLayer);
        }
        if let Err(error) = self.check_mount_overlay(mount) {
            if !matches!(error, TreeError::MountOverlayLimit(_)) {
                return Err(error);
            }
            if !close.iter().any(|&root| self.layer_mount(root) == mount) {
                if !evicted.iter().any(|&root| self.layer_mount(root) == mount) {
                    return Err(error);
                }
                // An exit snapshot retains its mount reservation. Reclaim that slot in this commit.
                close.clone_from(&evicted);
                sibling = None;
            }
        }
        self.validate_placement_graph(id, dependencies, &evicted)?;
        let modal_panel = request
            .portal
            .as_ref()
            .and_then(|portal| portal.modal_extent(layer))
            .or_else(|| {
                (layer.kind == LayerKind::Modal).then(|| {
                    layer
                        .parent_layer
                        .into_iter()
                        .flat_map(|parent| self.logical_layer_ancestors(parent))
                        .find_map(|parent| {
                            self.portal_modal_panel(parent).or_else(|| {
                                self.layers
                                    .portals
                                    .get(&parent)
                                    .and_then(|portal| portal.modal_extent(layer))
                            })
                        })
                })?
            });
        Ok(PreparedOpening {
            request,
            root,
            logical_opener,
            dismiss_open_bindings,
            mount,
            modal_panel,
            menu_group,
            close,
            keep_visible: replacing.filter(|&root| root == id),
            sibling: sibling.map(|sibling| sibling.root),
            reopening,
        })
    }

    fn commit_opening(&mut self, prepared: PreparedOpening) -> OpeningId {
        let PreparedOpening {
            request,
            root,
            logical_opener,
            dismiss_open_bindings,
            mount,
            modal_panel: panel,
            menu_group,
            close,
            keep_visible,
            sibling,
            reopening,
        } = prepared;
        let OpeningRequest {
            layer,
            surface,
            portal,
            floating,
            seat,
            command: opener,
            ..
        } = request;
        let id = layer.root;
        self.layers.next_command_openers.remove(&id);
        let (phase, keep_visible) = if reopening {
            self.reverse_exit(id);
            (super::ClosePhase::Reopen(id), Some(id))
        } else {
            self.cancel_exit(id);
            (super::ClosePhase::Immediate, keep_visible)
        };
        let recoveries = self.close_layer_set(close, LayerClose::Blur, phase, keep_visible);
        self.restore_layer_focus(recoveries, |_, _| true);
        if let Some(sibling) = sibling {
            let _ = self.retire_layer(sibling);
        }
        if menu_group != id {
            self.revalidate_layer_dismissal(menu_group);
        }
        let positioned = portal.is_some() || floating.is_some() || layer.position().is_some();
        let opening_seat = seat.map(|seat| seat.seat);
        let prior_surface = opening_seat.and_then(|seat| self.focus_surface(seat));
        let switched_idle_surface = opening_seat.is_some_and(|seat| {
            self.note_seat_surface(surface, seat);
            self.focused_for_seat(seat).is_none()
                && prior_surface != Some(surface)
                && self.focus_surface(seat) == Some(surface)
        });
        let open_generation = self.register_layer_scope(
            surface,
            layer,
            logical_opener,
            mount,
            (portal.is_some(), panel),
            opening_seat,
        );
        let local = self.layer_local_extent(id).is_some();
        let seats: SmallVec<[_; 1]> = self
            .focus_seats()
            .filter(|&seat| {
                let target = self.seat_scope_target(surface, seat);
                let in_extent = !local
                    || target.is_some_and(|node| self.layer_matches_mount(layer, Some(node)))
                    || target.is_none()
                        && (opening_seat == Some(seat)
                            || opening_seat.is_none() && seat == SeatId::PRIMARY);
                in_extent
                    && (self.focus_surface(seat).is_some_and(|root| {
                        root == surface
                            || layer.kind == LayerKind::Modal
                                && self.surface_ancestors(root).any(|node| node == surface)
                    }) || target.is_some()
                        || opening_seat == Some(seat)
                        || seat == SeatId::PRIMARY && self.focused().is_none())
            })
            .collect();
        let opener_node = logical_opener.map(|opener| opener.node);
        let prefer_opener = layer.kind == LayerKind::Menu && layer.prefer_anchor_focus_on_close;
        let idle_route_owner =
            opening_seat.filter(|seat| switched_idle_surface && !seats.contains(seat));
        let return_focus = seats
            .iter()
            .copied()
            .chain(idle_route_owner)
            .map(|seat| ReturnFocus {
                seat,
                surface: if opening_seat == Some(seat) {
                    prior_surface
                } else {
                    self.focus_surface(seat)
                }
                .and_then(|surface| self.occupant_id(surface)),
                target: self
                    .focused_for_seat(seat)
                    .map(|id| self.focus_address(id, seat)),
                opener: opener_node.map(|id| self.focus_address(id, seat)),
                prefer_opener,
                switched_idle_surface: opening_seat == Some(seat) && switched_idle_surface,
            })
            .collect();
        let command_seat = opener.as_ref().map(|opener| opener.seat());
        let mut command_openings = SmallVec::new();
        if let Some(opener) = opener.as_ref() {
            command_openings.push((
                opener.seat(),
                Arc::new(
                    opener
                        .as_ref()
                        .clone()
                        .for_layer_opening(id, open_generation),
                ),
            ));
        }
        let domain_hit = portal.as_ref().and_then(portal::Presentation::domain_hit);
        let trapping = layer.kind.traps_focus() && !layer.is_passive_menu();
        if trapping || layer.kind.is_popover() {
            for seat in seats.iter().copied() {
                if command_openings.iter().any(|(owner, _)| *owner == seat) {
                    continue;
                }
                if let Some(mut context) =
                    self.capture_command_context(surface, seat, opener_node.or(mount))
                    && !self.is_within(context.target(), id)
                {
                    if let Some(hit) = domain_hit {
                        context.set_domain_hit(self, hit.clone());
                    }
                    command_openings.push((
                        seat,
                        Arc::new(context.for_layer_opening(id, open_generation)),
                    ));
                }
            }
        }
        if mount.is_none() && panel.is_none() {
            self.clear_hovers(Some(id));
        }
        let state_parent = self.state_parent(id);
        let was_parked = self.layers.is_closed(id);
        if let Some(portal) = portal {
            self.layers.portals.insert(id, portal);
        }
        self.layers.roots.insert(id, Some(surface));
        self.layers.by_surface.entry(surface).or_default().push(id);
        let entry = OpenLayer {
            layer,
            surface,
            return_focus,
            menu_group,
            dismiss_attempt: None,
            dismiss_open_bindings,
            dismissal_revision: open_generation,
            exit_editing: LayerClose::Cancel,
            command_seat,
            command_openings,
            seat,
            command_opener: opener,
            floating,
            measurement: None,
            placement: PlacementStatus::Pending,
            available_size: None,
        };
        if let Some(owner) = mount
            && let Some(scope) = self.layers.mounts.get_mut(&owner)
        {
            scope.overlays += 1;
        }
        self.layers.insert_open_layer(entry);
        self.layers.links.insert(
            id,
            LayerLinks {
                open_child_layers: 0,
                active_descendant_lock: 0,
            },
        );
        if let Some(parent) = layer.parent_layer {
            self.update_open_child_count(parent, true);
            if layer.kind == LayerKind::Modal {
                self.invalidate_ancestor_dismissals(parent, open_generation);
            }
        }
        self.state_parent_changed(id, state_parent);
        self.project_layer_open(id);
        if positioned {
            self.reparent_layer_layout(id, None);
            self.mark_dirty(id, DirtyFlags::STYLE | DirtyFlags::LAYOUT);
        } else if let Some(parent) = self.parent(id) {
            if was_parked {
                self.reparent_layer_layout(id, Some(parent));
            } else {
                self.mark_semantics(parent);
            }
        }
        if self.layout.retire_surface(id) {
            self.mark_dirty(id, DirtyFlags::STYLE | DirtyFlags::LAYOUT);
        }
        self.layers_changed(id);
        if layer.kind == LayerKind::Modal {
            self.revoke_blocked_dismissals(surface);
        }
        if (trapping || layer.block_shortcuts) && !layer.is_passive_menu() {
            if let Some(mount) = panel.or(mount) {
                self.cancel_key_chord_in_route(mount);
            } else {
                self.cancel_key_chord(surface);
            }
        }
        if (trapping || layer.kind.is_popover()) && self.is_available(id) {
            for seat in seats {
                if layer.initial_focus_or_root && trapping {
                    if !self
                        .opening_autofocus(layer, surface, seat)
                        .or(layer.initial_focus)
                        .is_some_and(|child| {
                            self.is_within(child, id)
                                && self.restore_focus_directly(surface, seat, child)
                        })
                    {
                        self.restore_focus_directly(surface, seat, id);
                    }
                    continue;
                }
                let focused = layer
                    .initial_focus
                    .filter(|&child| {
                        self.is_within(child, id)
                            && self.can_interact_for_seat(
                                surface,
                                seat,
                                child,
                                Interaction::Restore,
                            )
                    })
                    .or_else(|| {
                        (layer.kind == LayerKind::Modal || layer.kind.is_popover())
                            .then(|| self.opening_autofocus(layer, surface, seat))
                            .flatten()
                    })
                    .is_some_and(|child| {
                        self.focus_in(surface, seat, Some(child), FocusCause::Restored)
                    });
                if !focused && trapping {
                    self.focus_layer(surface, id, seat, |_, _| true);
                }
            }
        }
        self.on_lifecycle_transition(if trapping {
            Transition::ModalOpened { root: id }
        } else {
            Transition::LayerOpened(id)
        });
        if !positioned {
            self.start_deferred_animation(id);
        }
        self.reconcile_pointer_hover(surface);
        OpeningId {
            root,
            generation: open_generation,
        }
    }

    fn opening_autofocus(&self, layer: Layer, surface: NodeId, seat: SeatId) -> Option<NodeId> {
        layer
            .auto_focus
            .then(|| self.autofocus_in(surface, layer.root, seat))
            .flatten()
    }

    fn validate_layer_geometry(
        &self,
        surface: NodeId,
        layer: Layer,
        floating: Option<FloatingSpec>,
        portal: Option<&portal::Presentation>,
        opener: Option<OccupantId>,
    ) -> Result<(), TreeError> {
        self.kind(layer.root).ok_or(TreeError::MissingNode)?;
        self.kind(surface).ok_or(TreeError::MissingNode)?;
        let mount = self.layer_mount_owner(layer);
        let valid_anchor = |anchor| self.layer_anchor_admitted(surface, layer.root, anchor, mount);
        let geometry_layer = layer.with(|layer| {
            if let Some(floating) = floating {
                layer.placement_target = Some(floating.target);
            }
        });
        let target = LayerStack::explicit_placement_target(layer, floating, portal.is_some());
        if !self.layer_stays_in_overlay_host(
            surface,
            geometry_layer,
            opener.map(|opener| opener.node),
        ) || self
            .surface_ancestors(surface)
            .any(|node| node == layer.root)
            || layer
                .anchor
                .is_some_and(|anchor| self.kind(anchor).is_none())
            || layer.placement.is_some() && target.is_none() && portal.is_none()
            || layer.hide_when_detached
                && Self::overlay_anchor(layer).is_some_and(|anchor| !valid_anchor(anchor))
            || target.is_some_and(|target| match target {
                PlacementTarget::Anchor(anchor) => {
                    !valid_anchor(anchor)
                        || portal.is_some_and(|portal| {
                            !self.is_available(anchor) || !portal.host.admits(self, anchor)
                        })
                }
                PlacementTarget::ViewportCenter => false,
                PlacementTarget::ViewportTop(top) => !top.is_finite(),
                PlacementTarget::Point(point) => !point.into_iter().all(f32::is_finite),
                PlacementTarget::Rect(rect) => {
                    ![rect.x, rect.y, rect.width, rect.height]
                        .into_iter()
                        .all(f32::is_finite)
                        || rect.width < 0.0
                        || rect.height < 0.0
                }
            })
        {
            return Err(TreeError::InvalidLayer);
        }
        Ok(())
    }

    pub(super) fn layer_anchor_admitted(
        &self,
        surface: NodeId,
        root: NodeId,
        anchor: NodeId,
        mount: Option<NodeId>,
    ) -> bool {
        self.kind(anchor).is_some()
            && !self.is_lexically_within(anchor, root)
            && self.anchor_presents_on(surface, anchor)
            && mount.is_none_or(|owner| self.mount_scope(anchor) == Some(owner))
    }

    fn capture_dismiss_open_bindings(
        &self,
        layer: Layer,
        mount: Option<NodeId>,
    ) -> Result<DismissOpenBindings, TreeError> {
        let root = self
            .occupant_id(layer.root)
            .and_then(|occupant| self.dismiss_open_binding(occupant, None))
            .map(|mut binding| {
                binding.mount = mount;
                binding
            });
        let (target, settled_root) = match layer.dismiss_open_target {
            None => (root, None),
            Some(target) if target == layer.root => {
                (Some(root.ok_or(TreeError::InvalidLayer)?), None)
            }
            Some(target) => {
                let occupant = self.occupant_id(target).ok_or(TreeError::InvalidLayer)?;
                let binding = self
                    .dismiss_open_binding(occupant, mount)
                    .ok_or(TreeError::InvalidLayer)?;
                (Some(binding), root)
            }
        };
        Ok(DismissOpenBindings {
            target,
            settled_root,
        })
    }

    fn apply_presentation_update(
        &mut self,
        root: NodeId,
        layer: Layer,
        floating: Option<FloatingSpec>,
        overlay_plane: bool,
        legacy: bool,
    ) -> Result<(), TreeError> {
        self.opening_id(root).ok_or(TreeError::InvalidLayer)?;
        let entry = self
            .layers
            .open_layer(root)
            .ok_or(TreeError::InvalidLayer)?;
        let old = entry.layer;
        let surface = entry.surface;
        let mount = self.layer_mount(root);
        if layer.root != root
            || layer.kind != old.kind
            || !legacy && layer.anchor != old.anchor
            || layer.parent_layer != old.parent_layer
            || self.layer_mount_owner(layer) != mount
        {
            return Err(TreeError::InvalidLayer);
        }
        let previous_portal = self.layers.portals.get(&root);
        if previous_portal.is_some() && layer.anchor != old.anchor {
            return Err(TreeError::InvalidLayer);
        }
        let mut portal = previous_portal.cloned();
        if overlay_plane && let Some(portal) = &mut portal {
            portal.overlay = true;
        }
        let dismiss_open_bindings = self.capture_dismiss_open_bindings(layer, mount)?;
        if layer.dismiss_open_target.is_some()
            && layer.dismiss_open_target == old.dismiss_open_target
            && dismiss_open_bindings.target.map(|target| target.occupant)
                != entry
                    .dismiss_open_bindings
                    .target
                    .map(|target| target.occupant)
        {
            return Err(TreeError::InvalidLayer);
        }
        let binding_changed = dismiss_open_bindings != entry.dismiss_open_bindings;
        if !binding_changed
            && old == layer
            && entry.floating == floating
            && portal.as_ref() == previous_portal
        {
            return Ok(());
        }
        self.validate_layer_geometry(
            surface,
            layer,
            floating,
            portal.as_ref(),
            self.stored_layer_opener(root),
        )?;
        let previous = self.layers.is_positioned(root);
        let geometry_changed = old.placement_target != layer.placement_target
            || old.position() != layer.position()
            || old.placement_size != layer.placement_size
            || entry.floating != floating
            || portal.as_ref() != previous_portal;
        let dependencies =
            LayerStack::dependencies(surface, layer, floating, portal.as_ref(), mount);
        let positioned = dependencies.positioned;
        let scope_changed = old != layer;
        let portal_kind_changed = portal.as_ref().map(|portal| portal.overlay)
            != previous_portal.map(|portal| portal.overlay);
        if dependencies != self.layers.placement_dependencies(root, mount) {
            self.validate_placement_graph(root, dependencies, &[])?;
        }
        let Some(entry) = self.layers.open_layer_mut(root) else {
            return Err(TreeError::InvalidLayer);
        };
        entry.layer = layer;
        entry.floating = floating;
        entry.dismiss_open_bindings = dismiss_open_bindings;
        if layer.kind == LayerKind::Menu
            && old.prefer_anchor_focus_on_close != layer.prefer_anchor_focus_on_close
        {
            for focus in &mut entry.return_focus {
                focus.prefer_opener = layer.prefer_anchor_focus_on_close;
            }
        }
        if portal_kind_changed && let Some(portal) = portal {
            self.layers.portals.insert(root, portal);
        }
        if binding_changed {
            self.revoke_layer_dismissal(root, crate::tree::next_identity());
        }
        if geometry_changed {
            if legacy || !positioned {
                self.clear_overlay_placement(root, PlacementStatus::Pending);
            }
            if !positioned && self.clear_layer_placement_metrics(root) {
                self.publish_placement_metrics_change(surface);
            }
            if previous != positioned {
                let parent = (!positioned).then(|| self.parent(root)).flatten();
                self.reparent_layer_layout(root, parent);
                if !positioned {
                    self.start_deferred_animation(root);
                }
            }
            if portal_kind_changed {
                self.mark_dirty(root, DirtyFlags::STYLE | DirtyFlags::LAYOUT);
            }
            self.request_layer_placement_update(root);
        } else if layer.hide_when_detached && !old.hide_when_detached {
            self.request_placement_refresh(surface);
        }
        if scope_changed {
            self.update_layer_scope(layer);
            let authorization_changed = old.outside_press != layer.outside_press
                || old.click_through_dismiss != layer.click_through_dismiss
                || old.managed_dismissal != layer.managed_dismissal
                || old.occlude != layer.occlude
                || old.dismiss_on_backdrop != layer.dismiss_on_backdrop
                || old.toggle_opener != layer.toggle_opener;
            if authorization_changed && !binding_changed {
                self.revoke_layer_dismissal(root, crate::tree::next_identity());
            } else {
                self.revalidate_layer_dismissal(root);
            }
            self.revalidate_menu_group_dismissal(root);
            self.invalidate(
                root,
                DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y,
                InvalidationCause::Interaction,
            );
            if old.occlude != layer.occlude || old.block_shortcuts != layer.block_shortcuts {
                self.invalidate_pointer_geometry();
            }
            if old.block_shortcuts != layer.block_shortcuts {
                self.cancel_key_chord_in_route(self.layer_local_extent(root).unwrap_or(surface));
            }
        }
        Ok(())
    }
}

impl LayerStack {
    pub(in crate::behaviors) fn placement_dependencies(
        &self,
        root: NodeId,
        mount: Option<NodeId>,
    ) -> PlacementDependencies {
        self.open_layer(root)
            .map_or_else(PlacementDependencies::default, |entry| {
                self.entry_dependencies(entry, mount)
            })
    }

    pub(in crate::behaviors) fn entry_dependencies(
        &self,
        entry: &OpenLayer,
        mount: Option<NodeId>,
    ) -> PlacementDependencies {
        Self::dependencies(
            entry.surface,
            entry.layer,
            entry.floating,
            self.portals.get(&entry.layer.root),
            mount,
        )
    }

    pub(in crate::behaviors) fn explicit_placement_target(
        layer: Layer,
        floating: Option<FloatingSpec>,
        portal: bool,
    ) -> Option<PlacementTarget> {
        floating.map(|spec| spec.target).or_else(|| {
            if portal {
                layer.placement_target
            } else {
                layer.position().map(|(target, _)| target)
            }
        })
    }

    fn dependencies(
        surface: NodeId,
        layer: Layer,
        floating: Option<FloatingSpec>,
        portal: Option<&portal::Presentation>,
        mount: Option<NodeId>,
    ) -> PlacementDependencies {
        let reference = Self::explicit_placement_target(layer, floating, portal.is_some());
        let anchor = match reference {
            Some(PlacementTarget::Anchor(node)) => Some(node),
            None if portal.is_some_and(|portal| portal.hit.is_none()) => layer.anchor,
            _ => None,
        };
        let positioned = portal.is_some() || reference.is_some();
        let detach_anchor = (layer.hide_when_detached
            && (portal.is_none() || layer.kind != LayerKind::Modal))
            .then(|| anchor.or_else(|| layer.placement_anchor()))
            .flatten();
        PlacementDependencies {
            surface: Some(surface),
            panel: portal.map(|portal| portal.host.panel()),
            anchor,
            mount: mount.filter(|&mount| {
                mount != layer.root && portal.is_none_or(|portal| portal.overlay) && positioned
            }),
            detach_anchor,
            positioned,
        }
    }
}
