//! Pointer arbitration against the last presented surface output.

use std::{collections::HashSet, time::Duration};

use dockspace::{
    geometry::LogicalPoint,
    host::{LogicalPointerEvent, PointerClearance, SurfaceDisplayList},
    model::{ItemId, SurfaceId},
    runtime::{
        DockspaceRuntimeError, DockspaceSession,
        paint::{DockspaceReceiverRole, SurfacePresentationArtifact},
        pointer::{
            HostPointerCapture, HostPointerEvent, HostPointerHit, PointerButton, PointerDeviceKind,
            PresentedDockReceiver,
        },
    },
};

use crate::{
    PanePlacement,
    pane::{contains, rect},
};

/// Visible tab header geometry for one presented item tab.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresentedTab {
    pub item: ItemId,
    pub bounds: fret_render::Rect,
    pub selected: bool,
}

/// Visible pane placements for a single committed surface, in back-to-front paint order.
#[derive(Debug, Clone, PartialEq)]
pub struct PresentedPaneMap {
    surface: SurfaceId,
    artifact: SurfacePresentationArtifact,
    panes: Vec<PanePlacement>,
    tabs: Vec<PresentedTab>,
    source_gaps: HashSet<ItemId>,
    background_contained: HashSet<ItemId>,
}

impl PresentedPaneMap {
    /// Build from a display list and its exact renderer artifact. Publish only after
    /// the upstream presentation commit confirms this artifact was presented.
    pub fn from_display_list(
        display: &SurfaceDisplayList,
        artifact: SurfacePresentationArtifact,
    ) -> Self {
        let surface = display.surface();
        let background_roots: HashSet<_> = display
            .contained_frames()
            .filter(|frame| !frame.is_frontmost)
            .map(|frame| frame.root)
            .collect();
        let mut panes = Vec::new();
        let mut source_gaps = HashSet::new();
        let mut background_contained = HashSet::new();
        for pane in display.panes() {
            if pane.paint.is_source_gap() {
                source_gaps.insert(pane.item);
                continue;
            }
            let placement = PanePlacement::from_owned(surface, pane);
            if placement
                .layout_bounds
                .intersection(placement.clip)
                .is_some()
            {
                panes.push(placement);
                if background_roots.contains(&pane.root) {
                    background_contained.insert(pane.item);
                }
            }
        }
        let tabs = display
            .tabs()
            .filter_map(|tab| {
                let item = tab.item?;
                let bounds = rect(tab.visible_bounds);
                (bounds.width > 0.0 && bounds.height > 0.0).then_some(PresentedTab {
                    item,
                    bounds,
                    selected: tab.selected,
                })
            })
            .collect();
        Self {
            surface,
            artifact,
            panes,
            tabs,
            source_gaps,
            background_contained,
        }
    }

    /// Returns visible item tab headers captured in this committed display list.
    pub fn tabs(&self) -> &[PresentedTab] {
        &self.tabs
    }

    /// Finds the topmost visible item tab header covering `point`.
    pub fn tab_at(&self, point: [f32; 2]) -> Option<PresentedTab> {
        self.tabs
            .iter()
            .rev()
            .copied()
            .find(|tab| contains(tab.bounds, point))
    }

    /// Checks that upstream still grants input authority to this exact output.
    pub fn matches(&self, dock: &DockspaceSession) -> bool {
        dock.presented_surface(self.surface)
            .is_some_and(|surface| surface.matches_presentation_artifact(self.artifact))
    }

    /// Returns whether this item has a temporary source gap in this output.
    pub fn is_source_gap(&self, item: ItemId) -> bool {
        self.source_gaps.contains(&item)
    }

    pub fn surface(&self) -> SurfaceId {
        self.surface
    }

    pub fn panes(&self) -> &[PanePlacement] {
        &self.panes
    }

    pub fn placement(&self, item: ItemId) -> Option<PanePlacement> {
        self.panes.iter().rfind(|pane| pane.item == item).copied()
    }

    fn hit(
        &self,
        dock: &DockspaceSession,
        point: LogicalPoint,
        device: PointerDeviceKind,
    ) -> Option<HostPointerHit> {
        let hit = dock.host_pointer_hit_for_device(self.surface, point, device)?;
        hit.surface()
            .matches_presentation_artifact(self.artifact)
            .then_some(hit)
    }

    fn hit_pane(
        &self,
        hit: HostPointerHit,
        point: LogicalPoint,
    ) -> Option<(PanePlacement, [f32; 2])> {
        if has_chrome(hit) {
            return None;
        }
        let body = hit.delivery().or(hit.drag_delivery())?;
        if role(body) != DockspaceReceiverRole::PaneBody {
            return None;
        }
        let bounds = rect(body.bounds());
        self.panes
            .iter()
            .rev()
            .filter(|pane| pane.clip == bounds)
            .find_map(|pane| {
                pane.hit_point(point_array(point))
                    .map(|local| (*pane, local))
            })
    }
}

/// The last known placement and local position for an exact pointer's captured pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneCapture {
    pub placement: PanePlacement,
    pub local: [f32; 2],
}

/// Decision for one edge; the caller retains the original event for pane delivery.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerRoute {
    Dock(LogicalPointerEvent),
    Pane { item: ItemId, local: [f32; 2] },
    Blocked,
}

/// Routes a logical edge in caller order, without changing its pointer, device, timestamp,
/// capture, or clearance. Supply `pane_capture` only for the event's exact pointer.
/// A retained capture outranks fresh hits and falls back to its stored origin or
/// local position when the current placement or event position is unavailable.
pub fn route_pointer(
    dock: &DockspaceSession,
    presented: &PresentedPaneMap,
    event: LogicalPointerEvent,
    pane_capture: Option<PaneCapture>,
) -> PointerRoute {
    if dock
        .host_pointer_manipulation_surface(event.pointer)
        .is_some()
        || event.capture == HostPointerCapture::ProviderEndpoint
    {
        return PointerRoute::Dock(event);
    }
    if let Some(capture) = pane_capture {
        let item = capture.placement.item;
        let local = event
            .position
            .filter(|_| event.surface == capture.placement.surface)
            .map_or(capture.local, |position| {
                let placement = if presented.surface == event.surface && presented.matches(dock) {
                    presented.placement(item).unwrap_or(capture.placement)
                } else {
                    capture.placement
                };
                placement.captured_point(point_array(position))
            });
        return PointerRoute::Pane { item, local };
    }
    let Some((hit, position)) = event_hit(dock, presented, event) else {
        return PointerRoute::Blocked;
    };
    if matches!(event.event, HostPointerEvent::Scrolled(_)) {
        if matches!(
            hit.scroll_delivery().map(role),
            Some(DockspaceReceiverRole::TabStripScroll | DockspaceReceiverRole::TabListMenuScroll)
        ) {
            return PointerRoute::Dock(event);
        }
    } else if has_chrome(hit) {
        return PointerRoute::Dock(event);
    }

    presented
        .hit_pane(hit, position)
        .map_or(PointerRoute::Blocked, |(pane, local)| PointerRoute::Pane {
            item: pane.item,
            local,
        })
}

/// Resolves a fresh pane hit using the exact presented dock output and its occlusion.
/// The caller supplies any application-level clearance for events such as file drops.
pub fn pane_hit(
    dock: &DockspaceSession,
    presented: &PresentedPaneMap,
    position: LogicalPoint,
    device: PointerDeviceKind,
) -> Option<(PanePlacement, [f32; 2])> {
    presented.hit_pane(presented.hit(dock, position, device)?, position)
}

/// Whether a primary press on a pane also belongs to dockspace for raising a
/// background contained frame. Submit that same edge upstream alongside pane delivery.
pub fn raises_contained(
    dock: &DockspaceSession,
    presented: &PresentedPaneMap,
    event: LogicalPointerEvent,
) -> bool {
    if !matches!(
        event.event,
        HostPointerEvent::ButtonPressed(PointerButton::Primary)
    ) {
        return false;
    }
    event_hit(dock, presented, event)
        .and_then(|(hit, position)| presented.hit_pane(hit, position))
        .is_some_and(|(pane, _)| presented.background_contained.contains(&pane.item))
}

fn event_hit(
    dock: &DockspaceSession,
    presented: &PresentedPaneMap,
    event: LogicalPointerEvent,
) -> Option<(HostPointerHit, LogicalPoint)> {
    if presented.surface != event.surface
        || event.clearance != PointerClearance::Unobstructed
        || event.capture == HostPointerCapture::Foreign
    {
        return None;
    }
    let position = event.position?;
    Some((
        presented.hit(dock, position, event.metadata.device())?,
        position,
    ))
}

fn has_chrome(hit: HostPointerHit) -> bool {
    [hit.delivery(), hit.drag_delivery()]
        .into_iter()
        .flatten()
        .any(|receiver| {
            !matches!(
                role(receiver),
                DockspaceReceiverRole::PaneBody | DockspaceReceiverRole::DropTarget
            )
        })
}

fn role(receiver: PresentedDockReceiver) -> DockspaceReceiverRole {
    receiver.descriptor().role()
}

fn point_array(point: LogicalPoint) -> [f32; 2] {
    [point.x() as f32, point.y() as f32]
}

/// Hostless spring-loaded tab-header hover switch during active drags.
///
/// While a drag hovers over an unselected tab header for `dwell`, returns that tab's
/// [`ItemId`] once so the host can activate it via [`activate_tab`] and reveal its pane
/// as a drop target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabSpringLoad {
    dwell: Duration,
    hover: Option<(SurfaceId, ItemId)>,
    elapsed: Duration,
    fired: bool,
}

impl Default for TabSpringLoad {
    fn default() -> Self {
        Self::new(Duration::from_millis(400))
    }
}

impl TabSpringLoad {
    pub fn new(dwell: Duration) -> Self {
        Self {
            dwell,
            hover: None,
            elapsed: Duration::ZERO,
            fired: false,
        }
    }

    pub fn dwell(&self) -> Duration {
        self.dwell
    }

    pub fn reset(&mut self) {
        self.hover = None;
        self.elapsed = Duration::ZERO;
        self.fired = false;
    }

    /// Advances the spring-load timer by injected `elapsed` while a drag hovers `point`.
    /// Returns `Some(item)` once when the dwell threshold expires on an unselected tab.
    pub fn update(
        &mut self,
        presented: &PresentedPaneMap,
        drag_active: bool,
        point: Option<[f32; 2]>,
        elapsed: Duration,
    ) -> Option<ItemId> {
        if !drag_active {
            self.reset();
            return None;
        }
        let target = point
            .and_then(|pt| presented.tab_at(pt))
            .filter(|tab| !tab.selected)
            .map(|tab| (presented.surface(), tab.item));
        let Some((surface, item)) = target else {
            self.reset();
            return None;
        };
        if self.hover != Some((surface, item)) {
            self.hover = Some((surface, item));
            self.elapsed = Duration::ZERO;
            self.fired = false;
        }
        if self.fired {
            return None;
        }
        self.elapsed = self.elapsed.saturating_add(elapsed);
        if self.elapsed >= self.dwell {
            self.fired = true;
            Some(item)
        } else {
            None
        }
    }
}

/// Activates an item's tab in one host frame commit (e.g. when [`TabSpringLoad`] fires).
pub fn activate_tab(
    dock: &mut DockspaceSession,
    item: ItemId,
) -> Result<bool, DockspaceRuntimeError> {
    let mut frame = dock.begin_host_frame()?;
    frame.select_item_current(item)?;
    let _ = frame.commit()?;
    Ok(true)
}
