use std::sync::{Arc, Weak};

use fret_render::{ClipBox, Homography2d, Rect};

use super::{Layer, LayerKind, PlacementTarget, authored_within};
use crate::{NodeId, SeatId, TreeError, TreeId, UiTree, UiValue, spatial::TransformSpace};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalClip {
    Panel,
    Surface,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalModal {
    Local,
    Surface,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NodeStamp(NodeId, u64);

impl NodeStamp {
    fn capture(tree: &UiTree, node: NodeId) -> Option<Self> {
        tree.kind(node)?;
        Some(Self(node, tree.semantics_id(node)))
    }

    fn is_live(self, tree: &UiTree) -> bool {
        Self::capture(tree, self.0) == Some(self) && tree.is_available(self.0)
    }
}

/// A generation-stamped destination on one presenting surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortalHost {
    tree: TreeId,
    surface: NodeStamp,
    panel: NodeStamp,
    clip: PortalClip,
    modal: PortalModal,
}

impl PortalHost {
    pub fn panel(self) -> NodeId {
        self.panel.0
    }

    pub fn is_live(self, tree: &UiTree) -> bool {
        self.tree == tree.id()
            && self.surface.is_live(tree)
            && self.panel.is_live(tree)
            && tree.anchor_presents_on(self.surface.0, self.panel())
            && tree.interaction_mount_live(self.panel())
    }

    fn admits(self, tree: &UiTree, node: NodeId) -> bool {
        tree.anchor_presents_on(self.surface.0, node)
            && tree.same_interaction_mount(self.panel(), node)
            && tree.command_scope_owner(self.panel()) == tree.command_scope_owner(node)
            && tree.interaction_mount_live(node)
    }
}

#[derive(Debug)]
struct DomainHitSnapshot {
    host: PortalHost,
    canvas: NodeStamp,
    key: UiValue,
    generation: u64,
    canvas_to_panel: Homography2d,
    rect: Rect,
}

/// A host-owned registration. Dropping it revokes previously captured hits.
#[derive(Debug)]
pub struct DomainHitRegistration(Arc<DomainHitSnapshot>);

impl DomainHitRegistration {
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
    pub fn target(&self) -> Option<(UiValue, u64)> {
        let hit = self.0.upgrade()?;
        Some((hit.key.clone(), hit.generation))
    }

    pub fn panel_rect(&self) -> Option<Rect> {
        Some(self.0.upgrade()?.rect)
    }

    pub fn is_live(&self, tree: &UiTree) -> bool {
        self.0.upgrade().is_some_and(|hit| hit.is_live(tree))
    }
}

impl DomainHitSnapshot {
    fn is_live(&self, tree: &UiTree) -> bool {
        self.host.is_live(tree)
            && self.canvas.is_live(tree)
            && self.host.admits(tree, self.canvas.0)
            && authored_within(tree, self.canvas.0, self.host.panel())
            && tree.canvas_to_panel(self.host, self.canvas.0) == Some(self.canvas_to_panel)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Presentation {
    host: PortalHost,
    opener: Option<NodeStamp>,
    hit: Option<DomainHit>,
    local_modal: bool,
}

impl Presentation {
    pub(super) fn modal_extent(&self) -> Option<NodeId> {
        self.local_modal.then_some(self.host.panel())
    }

    pub(super) fn domain_hit(&self) -> Option<&DomainHit> {
        self.hit.as_ref()
    }

    fn is_live(&self, tree: &UiTree) -> bool {
        self.host.is_live(tree)
            && self
                .opener
                .is_none_or(|opener| opener.is_live(tree) && self.host.admits(tree, opener.0))
            && self.hit.as_ref().is_none_or(|hit| hit.is_live(tree))
    }
}

impl UiTree {
    pub fn capture_portal_host(
        &self,
        surface: NodeId,
        panel: NodeId,
        clip: PortalClip,
        modal: PortalModal,
    ) -> Option<PortalHost> {
        let host = PortalHost {
            tree: self.id(),
            surface: NodeStamp::capture(self, surface)?,
            panel: NodeStamp::capture(self, panel)?,
            clip,
            modal,
        };
        host.is_live(self).then_some(host)
    }

    fn canvas_to_panel(&self, host: PortalHost, canvas: NodeId) -> Option<Homography2d> {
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
            canvas: NodeStamp::capture(self, canvas)?,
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
        mut layer: Layer,
        opener: Option<NodeId>,
        hit: Option<&DomainHit>,
        seat: SeatId,
    ) -> Result<(), TreeError> {
        let surface = host.surface.0;
        let root = layer.root;
        let target = if let Some(hit) = hit {
            let hit = hit.0.upgrade().ok_or(TreeError::InvalidLayer)?;
            if opener.is_some() || hit.host != host {
                return Err(TreeError::InvalidLayer);
            }
            Some(hit.canvas.0)
        } else {
            opener
        };
        let portal = Presentation {
            host,
            opener: target
                .map(|node| NodeStamp::capture(self, node).ok_or(TreeError::InvalidLayer))
                .transpose()?,
            hit: hit.cloned(),
            local_modal: layer.kind == LayerKind::Modal && host.modal == PortalModal::Local,
        };
        let presenting = tree_layer_source(self, root);
        if !portal.is_live(self)
            || !presenting.is_some_and(|node| host.admits(self, node))
            || !self.same_interaction_mount(root, host.panel())
            || self
                .surface_ancestors(host.panel())
                .any(|node| node == root)
            || target.is_some_and(|node| authored_within(self, node, root))
            || (layer.kind == LayerKind::Modal
                && host.modal == PortalModal::Surface
                && self.mount_scope(root).is_some())
        {
            return Err(TreeError::InvalidLayer);
        }
        if layer.parent_layer.is_none() {
            layer.parent_layer = target
                .or_else(|| self.parent(root))
                .and_then(|node| self.containing_layer(node));
        }
        layer.anchor = target;
        layer.placement_target = Some(PlacementTarget::Point([0.0, 0.0]));
        let context = if let Some(node) = target {
            let mut context = self
                .capture_command_context(surface, seat, Some(node))
                .ok_or(TreeError::InvalidLayer)?;
            if let Some(hit) = hit {
                context.set_domain_hit(self, hit.clone());
            }
            if !context.is_valid_in(self) {
                return Err(TreeError::InvalidLayer);
            }
            Some(Arc::new(context))
        } else {
            None
        };
        self.open_layer_inner(surface, layer, context, Some(portal))
    }

    pub fn portal_host(&self, root: NodeId) -> Option<PortalHost> {
        Some(self.layers.portals.get(&root)?.host)
    }

    pub(crate) fn portal_domain_hit(&self, root: NodeId) -> Option<&DomainHit> {
        self.layers.portals.get(&root)?.domain_hit()
    }

    pub(crate) fn portal_parent(&self, root: NodeId) -> Option<NodeId> {
        Some(self.portal_host(root)?.panel())
    }

    pub(crate) fn portal_modal_panel(&self, root: NodeId) -> Option<NodeId> {
        self.layers.portals.get(&root)?.modal_extent()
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
        self.layers
            .portals
            .get(&root)
            .is_none_or(|portal| portal.is_live(self) && portal.host.admits(self, root))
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
        let host = self.portal_host(root)?;
        let (world, clip) = self.portal_panel_space(host.panel())?;
        Some((world, (host.clip == PortalClip::Panel).then_some(clip)))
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
        self.placement_viewport(host.surface.0)
            .is_some_and(|view| view.contains(point[0], point[1]))
            && clip.is_none_or(|clip| {
                world
                    .unproject(point)
                    .is_some_and(|point| clip.resolve(self.space_snap(root, world)).contains(point))
            })
    }

    pub(in crate::behaviors) fn portal_placement(
        &self,
        root: NodeId,
    ) -> Option<(Rect, Option<(Rect, bool)>)> {
        let portal = self.layers.portals.get(&root)?;
        let panel = portal.host.panel();
        let bounds = self.local_bounds(panel)?;
        let viewport = Rect::new(0.0, 0.0, bounds.width, bounds.height);
        let anchor = if let Some(hit) = &portal.hit {
            Some((hit.panel_rect()?, self.layout.direction(panel).is_rtl()))
        } else if let Some(opener) = portal.opener {
            let bounds = self.local_bounds(opener.0)?;
            let to_panel = self.canvas_to_panel(portal.host, opener.0)?;
            let rect = to_panel.bounds(Rect::new(0.0, 0.0, bounds.width, bounds.height))?;
            Some((rect, self.layout.direction(opener.0).is_rtl()))
        } else {
            None
        };
        Some((viewport, anchor))
    }
}

fn tree_layer_source(tree: &UiTree, root: NodeId) -> Option<NodeId> {
    tree.kind(root)?;
    Some(if tree.layers.is_closed(root) {
        tree.parent(root)?
    } else {
        root
    })
}
