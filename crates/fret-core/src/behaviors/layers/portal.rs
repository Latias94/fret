use std::sync::{Arc, Weak};

use fret_render::{ClipBox, Homography2d, Rect};

use super::{
    FloatingSpec, Layer, LayerKind, OpenLayer, OpenPresentation, PlacementStatus, PlacementTarget,
    PresentationSeat, PresentationSource, authored_within,
};
use crate::{
    CommandContext, NodeId, OccupantId, SeatId, TreeError, UiTree, UiValue, spatial::TransformSpace,
};

/// Clipping boundary for a portal's presented content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalClip {
    /// Clips to the portal panel as well as the presenting surface.
    Panel,
    /// Clips to the presenting surface, allowing content to extend beyond the panel.
    Surface,
}

/// Interaction extent of a modal opened through a portal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalModal {
    /// Confines modal blocking to the host panel.
    Local,
    /// Extends modal blocking to the presenting surface.
    Surface,
}

/// A generation-stamped destination on one presenting surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortalHost {
    surface: OccupantId,
    panel: OccupantId,
    clip: PortalClip,
    modal: PortalModal,
}

impl PortalHost {
    /// Returns the retained panel node that supplies the portal coordinate space.
    pub fn panel(self) -> NodeId {
        self.panel.node
    }

    /// Checks that both occupants still present on the same surface in a live mount.
    pub fn is_live(self, tree: &UiTree) -> bool {
        self.surface.is_live_in(tree)
            && self.panel.is_live_in(tree)
            && tree.is_available(self.surface.node)
            && tree.is_available(self.panel.node)
            && tree.anchor_presents_on(self.surface.node, self.panel())
            && tree.interaction_mount_live(self.panel())
    }

    /// Returns the surface that presents the host panel.
    pub fn surface(self) -> NodeId {
        self.surface.node
    }

    pub(super) fn admits(self, tree: &UiTree, node: NodeId) -> bool {
        tree.anchor_presents_on(self.surface.node, node) && self.admits_owner(tree, node)
    }

    fn admits_owner(self, tree: &UiTree, node: NodeId) -> bool {
        tree.same_interaction_mount(self.panel(), node)
            && tree.command_scope_owner(self.panel()) == tree.command_scope_owner(node)
            && tree.interaction_mount_live(node)
    }
}

/// A mounted declarative portal's resolved destination and authored presentation policy.
#[derive(Debug, Clone, PartialEq)]
pub struct PortalSpec {
    /// Admitted host, including its clip and modal extent.
    pub host: PortalHost,
    /// Seat configured by the mount for authored openings.
    pub seat: PresentationSeat,
    /// Retained geometric anchor, if declared.
    pub anchor: Option<OccupantId>,
    /// Logical placement and collision/projection policies.
    pub floating: Option<FloatingSpec>,
    /// Layer category selected by an explicit `layer` property or semantic anatomy.
    pub kind: Option<LayerKind>,
    /// Authored safe focus endpoint, if one was resolved.
    pub initial_focus: Option<NodeId>,
    /// Explicit Escape policy, if authored.
    pub dismiss_on_escape: Option<bool>,
    /// Explicit outside-press policy, if authored.
    pub dismiss_on_backdrop: Option<bool>,
    /// Explicit focus-blur dismissal policy, if authored.
    pub dismiss_on_blur: Option<bool>,
    /// Explicit outside-wheel dismissal policy, if authored.
    pub dismiss_on_wheel: Option<bool>,
    /// Command invocation associated with the declared anchor and seat.
    pub command: Option<Arc<CommandContext>>,
}

#[derive(Debug)]
pub(in crate::behaviors) struct DeclarativePortal {
    owner: NodeId,
    root: OccupantId,
    managed: bool,
    spec: Option<PortalSpec>,
}

impl UiTree {
    /// Publishes the mount's resolved portal policy for headless presentation controllers.
    pub fn publish_declarative_portal(
        &mut self,
        owner: NodeId,
        root: NodeId,
        managed: bool,
        spec: Option<PortalSpec>,
    ) {
        if let Some(root) = self.occupant_id(root) {
            self.layers.declarative_portals.insert(
                root.node,
                DeclarativePortal {
                    owner,
                    root,
                    managed,
                    spec,
                },
            );
        }
    }

    /// Retains portal declarations still present in a mount after reconciliation.
    pub fn retain_declarative_portals(&mut self, owner: NodeId, includes: impl Fn(NodeId) -> bool) {
        self.layers
            .declarative_portals
            .retain(|node, portal| portal.owner != owner || includes(*node));
    }

    /// Returns the resolved policy of a mounted, available declarative portal.
    pub fn declarative_portal_spec(&self, root: NodeId) -> Option<&PortalSpec> {
        self.declarative_portal(root)?.spec.as_ref()
    }

    /// Returns a controller-managed declaration and its policy when its endpoints are available.
    pub fn controlled_portal(&self, root: NodeId) -> Option<Option<&PortalSpec>> {
        let portal = self.declarative_portal(root)?;
        portal.managed.then_some(portal.spec.as_ref())
    }

    fn declarative_portal(&self, root: NodeId) -> Option<&DeclarativePortal> {
        let portal = self.layers.declarative_portals.get(&root)?;
        portal.root.is_live_in(self).then_some(portal)
    }

    pub(crate) fn forget_declarative_portal(&mut self, root: NodeId) {
        self.layers.declarative_portals.remove(&root);
    }
}

#[derive(Debug)]
struct DomainHitSnapshot {
    host: PortalHost,
    canvas: OccupantId,
    key: UiValue,
    generation: u64,
    canvas_to_panel: Homography2d,
    rect: Rect,
}

/// A host-owned registration. Dropping it revokes previously captured hits.
#[derive(Debug)]
pub struct DomainHitRegistration(Arc<DomainHitSnapshot>);

impl DomainHitRegistration {
    /// Captures a receipt whose registration can still be revoked by dropping this handle.
    pub fn hit(&self) -> DomainHit {
        DomainHit(Arc::downgrade(&self.0))
    }
}

/// A canvas hit receipt. Its business target has no retained node identity.
#[derive(Debug, Clone)]
pub struct DomainHit(Weak<DomainHitSnapshot>);

impl PartialEq for DomainHit {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

impl DomainHit {
    pub(super) fn admitted_canvas(
        &self,
        tree: &UiTree,
        host: PortalHost,
    ) -> Result<NodeId, TreeError> {
        self.0
            .upgrade()
            .filter(|hit| hit.host == host && hit.is_live(tree))
            .map(|hit| hit.canvas.node)
            .ok_or(TreeError::InvalidLayer)
    }

    /// Returns the host's logical key and generation while the registration is held.
    /// Check [`Self::is_live`] before routing through the receipt.
    pub fn target(&self) -> Option<(UiValue, u64)> {
        let hit = self.0.upgrade()?;
        Some((hit.key.clone(), hit.generation))
    }

    /// Returns the captured panel-local rectangle in logical pixels while registered.
    pub fn panel_rect(&self) -> Option<Rect> {
        Some(self.0.upgrade()?.rect)
    }

    /// Checks that the registration, portal host, canvas occupant, and relative transform are current.
    pub fn is_live(&self, tree: &UiTree) -> bool {
        self.0.upgrade().is_some_and(|hit| hit.is_live(tree))
    }
}

impl DomainHitSnapshot {
    fn is_live(&self, tree: &UiTree) -> bool {
        self.host.is_live(tree)
            && self.canvas.is_live_in(tree)
            && tree.is_available(self.canvas.node)
            && self.host.admits(tree, self.canvas.node)
            && authored_within(tree, self.canvas.node, self.host.panel())
            && tree.canvas_to_panel(self.host, self.canvas.node) == Some(self.canvas_to_panel)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Presentation {
    pub(super) host: PortalHost,
    pub(super) opener: Option<OccupantId>,
    pub(super) hit: Option<DomainHit>,
    pub(super) overlay: bool,
    pub(super) explicit_command: bool,
}

impl Presentation {
    pub(super) fn new(host: PortalHost, overlay: bool) -> Self {
        Self {
            host,
            opener: None,
            hit: None,
            overlay,
            explicit_command: false,
        }
    }

    pub(super) fn modal_extent(&self, layer: Layer) -> Option<NodeId> {
        (layer.kind == LayerKind::Modal && self.host.modal == PortalModal::Local)
            .then_some(self.host.panel())
    }

    pub(super) fn domain_hit(&self) -> Option<&DomainHit> {
        self.hit.as_ref()
    }

    fn is_live(&self, tree: &UiTree) -> bool {
        self.host.is_live(tree) && self.hit.as_ref().is_none_or(|hit| hit.is_live(tree))
    }
}

impl UiTree {
    /// Captures a portal destination for a live panel on `surface` using explicit clipping
    /// and modal policies. Returns `None` when either occupant or their presentation is unavailable.
    pub fn capture_portal_host(
        &self,
        surface: NodeId,
        panel: NodeId,
        clip: PortalClip,
        modal: PortalModal,
    ) -> Option<PortalHost> {
        let host = PortalHost {
            surface: self.occupant_id(surface)?,
            panel: self.occupant_id(panel)?,
            clip,
            modal,
        };
        host.is_live(self).then_some(host)
    }

    pub(in crate::behaviors) fn canvas_to_panel(
        &self,
        host: PortalHost,
        canvas: NodeId,
    ) -> Option<Homography2d> {
        Some(
            self.world_homography(host.panel())?
                .inverse()?
                .compose(self.world_homography(canvas)?),
        )
    }

    /// Registers a domain target observed in an explicit rectangle in panel-local coordinates.
    pub fn register_domain_hit(
        &self,
        host: PortalHost,
        canvas: NodeId,
        key: UiValue,
        generation: u64,
        panel_rect: Rect,
    ) -> Option<DomainHitRegistration> {
        if !matches!(&key, UiValue::Str(key) if !key.is_empty())
            && !matches!(key, UiValue::I64(_) | UiValue::U64(_))
            || ![
                panel_rect.x,
                panel_rect.y,
                panel_rect.width,
                panel_rect.height,
            ]
            .into_iter()
            .all(f32::is_finite)
            || panel_rect.width <= 0.0
            || panel_rect.height <= 0.0
        {
            return None;
        }
        let hit = DomainHitSnapshot {
            host,
            canvas: self.occupant_id(canvas)?,
            key,
            generation,
            canvas_to_panel: self.canvas_to_panel(host, canvas)?,
            rect: panel_rect,
        };
        hit.is_live(self)
            .then(|| DomainHitRegistration(Arc::new(hit)))
    }

    /// Opens an independently placed layer in the panel's coordinate system.
    pub fn open_portal(
        &mut self,
        host: PortalHost,
        layer: Layer,
        opener: Option<NodeId>,
        hit: Option<&DomainHit>,
        seat: SeatId,
    ) -> Result<(), TreeError> {
        let mut request =
            OpenPresentation::portal_panel(host, layer, self.capture_presentation_seat(seat));
        request.source = match (opener, hit) {
            (Some(_), Some(_)) => return Err(TreeError::InvalidLayer),
            (Some(opener), None) => PresentationSource::Anchor(opener),
            (None, Some(hit)) => PresentationSource::DomainHit(hit),
            (None, None) => PresentationSource::None,
        };
        self.open_legacy_presentation(request, false)
    }

    pub(super) fn validate_portal_opening(
        &self,
        portal: &Presentation,
        layer: Layer,
        floating: Option<FloatingSpec>,
        opener: Option<NodeId>,
    ) -> Result<(), TreeError> {
        let root = layer.root;
        let host = portal.host;
        let admitted = |node| {
            self.is_available(node) && host.admits(self, node) && !authored_within(self, node, root)
        };
        let opening_anchor = portal.opener.map(|opener| opener.node).or(layer.anchor);
        let admit_opener = portal.explicit_command || opener != layer.parent_layer;
        let presenting = tree_layer_source(self, root);
        if !portal.is_live(self)
            || portal.opener.is_some_and(|opener| !opener.is_live_in(self))
            || opening_anchor.is_some_and(|node| !admitted(node))
            || admit_opener && opener.is_some_and(|node| !admitted(node))
            || !presenting.is_some_and(|node| host.admits(self, node))
            || !host.admits_owner(self, root)
            || self
                .surface_ancestors(host.panel())
                .any(|node| node == root)
            || layer.kind == LayerKind::Modal
                && host.modal == PortalModal::Surface
                && self.mount_scope(root).is_some()
            || floating.is_some_and(
                |spec| matches!(spec.target, PlacementTarget::Anchor(node) if !admitted(node)),
            )
        {
            return Err(TreeError::InvalidLayer);
        }
        Ok(())
    }

    /// The effective clip host for a portal or a layer on a world-space surface.
    pub fn portal_host(&self, root: NodeId) -> Option<PortalHost> {
        self.layers
            .portals
            .get(&root)
            .map(|portal| portal.host)
            .or_else(|| {
                let surface = self.occupant_id(self.world_overlay_surface(root)?)?;
                let mount = self
                    .layer_mount(root)
                    .and_then(|mount| self.occupant_id(mount));
                Some(PortalHost {
                    surface,
                    panel: mount.unwrap_or(surface),
                    clip: PortalClip::Surface,
                    modal: if mount.is_some() {
                        PortalModal::Local
                    } else {
                        PortalModal::Surface
                    },
                })
            })
    }

    fn world_overlay_surface(&self, root: NodeId) -> Option<NodeId> {
        if self.layers.world_overlay_hosts.is_empty() {
            return None;
        }
        let surface = self.layer_surface(root)?;
        self.layers
            .world_overlay_hosts
            .contains(&surface)
            .then_some(surface)
    }

    pub(crate) fn portal_domain_hit(&self, root: NodeId) -> Option<&DomainHit> {
        self.layers.portals.get(&root)?.domain_hit()
    }

    pub(crate) fn portal_parent(&self, root: NodeId) -> Option<NodeId> {
        Some(self.layers.portals.get(&root)?.host.panel())
    }

    pub(crate) fn portal_modal_area(
        &self,
        root: NodeId,
    ) -> Option<(Rect, TransformSpace, ClipBox)> {
        let panel = self.portal_modal_panel(root)?;
        let surface = self.layer_surface(root)?;
        let visible = self
            .mount_interaction_bounds(panel)?
            .intersection(self.placement_viewport(surface)?)?;
        let (world, clip) = self.portal_panel_space(panel)?;
        Some((visible, world, clip))
    }

    pub(crate) fn portal_is_live(&self, root: NodeId) -> bool {
        !self.layers.portals.contains_key(&root)
            || self
                .layers
                .open_layer(root)
                .is_some_and(|entry| self.portal_entry_is_live(entry))
    }

    pub(super) fn portal_entry_is_live(&self, entry: &OpenLayer) -> bool {
        let root = entry.layer.root;
        self.layers.portals.get(&root).is_none_or(|portal| {
            let admit_opener = entry.layer.anchor.is_some() || portal.explicit_command;
            let anchor = self.geometric_anchor(root);
            portal.is_live(self)
                && entry.seat.is_some_and(|seat| self.is_seat_stamp_live(seat))
                && anchor.is_none_or(|anchor| {
                    self.is_available(anchor) && portal.host.admits(self, anchor)
                })
                && portal.host.admits(self, root)
                && self.stored_layer_opener(root).is_none_or(|opener| {
                    opener.is_live_in(self)
                        && self.is_available(opener.node)
                        && if admit_opener {
                            portal.host.admits(self, opener.node)
                        } else {
                            self.anchor_presents_on(portal.host.surface.node, opener.node)
                        }
                })
        })
    }

    pub(crate) fn reap_portals(&mut self) {
        if self
            .layers
            .portals
            .keys()
            .any(|&root| !self.portal_is_live(root))
        {
            self.retire_detached_layers(None);
        }
    }

    pub(crate) fn portal_space(&self, root: NodeId) -> Option<(TransformSpace, Option<ClipBox>)> {
        let fallback = if let Some(entry) = self.layers.open_layer(root) {
            let failed = entry.placement == PlacementStatus::Unprojectable;
            if entry.placement == PlacementStatus::Hidden
                || entry.layer.kind != LayerKind::Modal
                    && (failed
                        || self.layers.overlay_panel(root).is_some()
                            && entry.placement == PlacementStatus::Pending)
            {
                return None;
            }
            failed && entry.layer.kind == LayerKind::Modal
        } else {
            false
        };
        let Some(host) = self.layers.portals.get(&root).map(|portal| portal.host) else {
            self.world_overlay_surface(root)?;
            return Some((TransformSpace::IDENTITY, None));
        };
        let (world, clip) = self.portal_panel_space(host.panel())?;
        Some((
            world,
            (host.clip == PortalClip::Panel || fallback && host.modal == PortalModal::Local)
                .then_some(clip),
        ))
    }

    fn portal_panel_space(&self, panel: NodeId) -> Option<(TransformSpace, ClipBox)> {
        let bounds = self.local_bounds(panel)?;
        let clip = self.padding_clip(
            panel,
            Rect::new(0.0, 0.0, bounds.width, bounds.height),
            [true; 2],
        );
        Some((self.world_space(panel)?, clip))
    }

    pub(crate) fn portal_contains_point(&self, root: NodeId, point: [f32; 2]) -> bool {
        let Some(host) = self.portal_host(root) else {
            return true;
        };
        let Some((world, clip)) = self.portal_space(root) else {
            return false;
        };
        self.placement_viewport(host.surface.node)
            .is_some_and(|view| view.contains(point[0], point[1]))
            && clip.is_none_or(|clip| {
                world
                    .unproject(point)
                    .is_some_and(|point| clip.resolve(self.space_snap(root, world)).contains(point))
            })
    }

    #[cfg(test)]
    fn portal_placement(&self, root: NodeId) -> Option<(Rect, Option<(Rect, bool)>)> {
        let portal = self.layers.portals.get(&root)?;
        let panel = portal.host.panel();
        let bounds = self.local_bounds(panel)?;
        let viewport = Rect::new(0.0, 0.0, bounds.width, bounds.height);
        let anchor = if let Some(hit) = &portal.hit {
            Some((hit.panel_rect()?, self.layout.direction(panel).is_rtl()))
        } else if let Some(anchor) = self.layers.layer(root)?.anchor {
            let bounds = self.local_bounds(anchor)?;
            let to_panel = self.canvas_to_panel(portal.host, anchor)?;
            let rect = to_panel.bounds(Rect::new(0.0, 0.0, bounds.width, bounds.height))?;
            Some((rect, self.layout.direction(anchor).is_rtl()))
        } else {
            None
        };
        Some((viewport, anchor))
    }
}

fn tree_layer_source(tree: &UiTree, root: NodeId) -> Option<NodeId> {
    tree.kind(root)?;
    if tree.layers.is_layer_root(root) {
        tree.parent(root)
            .or_else(|| tree.layers.surface(root).filter(|&surface| surface == root))
    } else {
        Some(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NodeKind, NodeStyle, OverlayHostScope, PointerButton, PointerId, ScopeKind,
        behaviors::{Placement, PlacementAdjustments},
        input::PointerPhase,
        layout::{LayoutPass, Length, RootSizing, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{ClipShape, Color, DrawCmd, DrawList};

    #[test]
    fn world_scope_contains_parked_branches_and_reconciles_reparenting() {
        let mut tree = UiTree::new();
        let screen = tree.spawn(NodeKind::Box, NodeStyle::default());
        let world = tree.spawn(NodeKind::Box, NodeStyle::default());
        let parked = tree
            .spawn_child(world, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let nested = tree
            .spawn_child(parked, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let tooltip = tree.spawn(NodeKind::Box, NodeStyle::default());
        let opener = tree
            .spawn_child(screen, NodeKind::Box, NodeStyle::default())
            .unwrap();

        tree.set_overlay_host_scope(world, OverlayHostScope::WorldSpace3D)
            .unwrap();
        tree.park_layer(parked).unwrap();
        assert_eq!(
            tree.open_layer(screen, Layer::new(nested, LayerKind::Tooltip)),
            Err(TreeError::InvalidLayer),
        );
        assert_eq!(
            tree.open_layer(parked, Layer::new(tooltip, LayerKind::Tooltip)),
            Err(TreeError::InvalidLayer),
        );
        let detached = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.open_layer(screen, Layer::new(detached, LayerKind::Tooltip))
            .unwrap();
        tree.append_child(world, detached).unwrap();
        assert!(
            tree.surface_layers(screen)
                .all(|layer| layer.root != detached)
        );
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([100.0; 2])).for_root(screen, RootSizing::Surface),
        );
        assert_eq!(tree.layer_surface(detached), None);

        let context = tree
            .capture_command_context(world, SeatId::PRIMARY, Some(world))
            .unwrap();
        assert!(tree.set_next_layer_command_context(tooltip, Arc::new(context)));
        assert_eq!(
            tree.open_layer(screen, Layer::new(tooltip, LayerKind::Tooltip)),
            Err(TreeError::InvalidLayer),
        );
        tree.open_layer(world, Layer::new(tooltip, LayerKind::Tooltip))
            .unwrap();
        assert!(tree.close_layer(tooltip));

        let anchored =
            Layer::new(tooltip, LayerKind::Tooltip).with(|layer| layer.anchor = Some(opener));
        tree.open_layer(screen, anchored).unwrap();
        tree.append_child(world, opener).unwrap();
        assert_eq!(tree.layer_surface(tooltip), None);
        tree.open_layer(world, anchored).unwrap();

        tree.append_child(screen, world).unwrap();
        assert_eq!(tree.layer_surface(tooltip), None);
        assert_eq!(tree.overlay_host_scope(world), OverlayHostScope::Surface);
        assert_eq!(
            tree.set_overlay_host_scope(world, OverlayHostScope::WorldSpace3D),
            Err(TreeError::InvalidLayer),
        );
    }

    #[test]
    fn world_menu_clips_paint_and_input_to_its_own_viewport() {
        let mut tree = UiTree::new();
        let screen = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                width: Length::Percent(100.0),
                height: Length::Percent(100.0),
                ..Default::default()
            },
        );
        let panel = tree.spawn(NodeKind::Box, NodeStyle::default());
        let menu = tree
            .spawn_child(
                panel,
                NodeKind::Box,
                NodeStyle {
                    width: Length::Px(40.0),
                    height: Length::Px(12.0),
                    background: Color::WHITE,
                    ..Default::default()
                },
            )
            .unwrap();
        tree.park_layer(menu).unwrap();
        tree.set_overlay_host_scope(panel, OverlayHostScope::WorldSpace3D)
            .unwrap();
        assert_eq!(tree.park_layer(panel), Err(TreeError::InvalidLayer));
        assert_eq!(
            tree.set_overlay_host_scope(menu, OverlayHostScope::WorldSpace3D),
            Err(TreeError::InvalidLayer),
        );

        let layer = Layer::new(menu, LayerKind::Menu).with(|layer| {
            layer.dismiss_on_backdrop = true;
            layer.placement_target = Some(PlacementTarget::Point([80.0, 20.0]));
            layer.placement = Some(Placement {
                adjustments: PlacementAdjustments::empty(),
                ..Default::default()
            });
        });
        assert_eq!(tree.open_layer(screen, layer), Err(TreeError::InvalidLayer));
        tree.open_layer(panel, layer).unwrap();
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([300.0, 200.0]))
                .for_root(screen, RootSizing::Surface),
        );

        let mut text = TextLayoutCache::new();
        let mut paint = PaintCache::default();
        let mut draw = DrawList::default();
        for width in [100.0, 90.0] {
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([width, 80.0]))
                    .for_root(panel, RootSizing::Surface),
            );
            assert_eq!(
                tree.layer_placement(menu).unwrap().bounds,
                Rect::new(80.0, 20.0, 40.0, 12.0)
            );
            assert_eq!(tree.hit_test(panel, [85.0, 25.0]), Some(menu));
            let outside = [width + 1.0, 25.0];
            assert_eq!(tree.inspect_hit_test(panel, outside), None);
            let outside_press =
                PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, outside);
            assert!(
                !tree
                    .dispatch_surface_pointer(panel, outside_press, Default::default())
                    .consumed
            );
            assert_eq!(tree.hit_test(screen, outside), Some(screen));

            extract_draw_list(&tree, panel, &mut text, &mut paint, 1.0, &mut draw);
            let viewport = ClipShape::rect(Rect::new(0.0, 0.0, width, 80.0));
            let mut clips = Vec::new();
            let mut menu_painted = false;
            for command in draw.commands() {
                match *command {
                    DrawCmd::PushClip(clip) => clips.push(clip),
                    DrawCmd::PopClip => {
                        clips.pop().unwrap();
                    }
                    DrawCmd::SdfQuad { fill, .. } if fill == Color::WHITE => {
                        assert!(clips.contains(&viewport));
                        menu_painted = true;
                    }
                    _ => {}
                }
            }
            assert!(menu_painted && clips.is_empty());
        }
        extract_draw_list(&tree, screen, &mut text, &mut paint, 1.0, &mut draw);
        assert!(!draw.commands().iter().any(
            |command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == Color::WHITE)
        ));
    }

    #[test]
    fn an_anchorless_portal_preserves_panel_placement_inside_a_popup() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
        let panel = tree
            .spawn_child(popup, NodeKind::Box, NodeStyle::default())
            .unwrap();
        tree.set_bounds(panel, Rect::new(10.0, 20.0, 40.0, 30.0));
        tree.open_layer(surface, Layer::new(popup, LayerKind::Popover))
            .unwrap();

        let host = tree
            .capture_portal_host(surface, panel, PortalClip::Panel, PortalModal::Local)
            .unwrap();
        for kind in [LayerKind::Popover, LayerKind::Persistent] {
            let portal = tree
                .spawn_child(panel, NodeKind::Box, NodeStyle::default())
                .unwrap();
            tree.open_portal(host, Layer::new(portal, kind), None, None, SeatId::PRIMARY)
                .unwrap();
            assert_eq!(tree.layer_logical_opener(portal), tree.occupant_id(popup));
            assert_eq!(
                tree.portal_placement(portal),
                Some((Rect::new(0.0, 0.0, 40.0, 30.0), None))
            );
        }
    }

    #[test]
    fn a_parked_root_can_switch_between_overlay_and_portal_presentations() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let opener = tree
            .spawn_child(surface, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let popup = tree
            .spawn_child(surface, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let host = tree
            .capture_portal_host(surface, surface, PortalClip::Surface, PortalModal::Local)
            .unwrap();
        tree.park_layer(popup).unwrap();
        let parked = tree
            .scope_tree()
            .scope_for(popup, ScopeKind::Overlay)
            .unwrap();
        assert!(!tree.scope_record(parked).unwrap().active);

        let layer = Layer::new(popup, LayerKind::Popover).with(|layer| layer.anchor = Some(opener));
        tree.open_portal(host, layer, Some(opener), None, SeatId::PRIMARY)
            .unwrap();
        let portal_scope = tree.nearest_scope(popup).unwrap();
        assert_eq!(
            tree.scope_record(portal_scope).unwrap().kind,
            ScopeKind::Portal
        );
        assert!(tree.scope_tree().get(parked).is_none());
        let portal_hop = tree.popup_hop_credential(surface, popup).unwrap();

        assert!(tree.close_layer(popup));
        tree.open_layer(surface, layer).unwrap();
        let overlay_scope = tree.nearest_scope(popup).unwrap();
        assert_eq!(
            tree.scope_record(overlay_scope).unwrap().kind,
            ScopeKind::Overlay
        );
        assert!(tree.scope_tree().get(portal_scope).is_none());
        assert!(!tree.validate_popup_hop(portal_hop));
        assert!(tree.popup_hop_credential(surface, popup).is_some());
    }
}
