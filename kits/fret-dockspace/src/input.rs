//! Hostless synchronous pointer arbitration, drag/resize gestures, and tab spring-loading.

use std::time::Duration;

use dockspace::{
    CloseOutcome, CloseScope, DesktopDragInput, DockEffect, DockError, Dockspace, DragModifiers,
    DragSource, DragUpdate, FloatingId, ItemId, LayoutMetrics, LogicalPoint, NodeId, SurfaceId,
    TabKey,
};
use dockspace_chrome::TabStripHit;
use fret_core::{InputDeviceId, PointerButton, PointerId};

use crate::{DockChromeState, PanePlacement, PointerClearance, SolvedSurface, SurfaceHit};

const DRAG_THRESHOLD_PX: f64 = 4.0;
const TAB_SCROLL_STEP_PX: f64 = 120.0;

/// The last known placement and local position for an exact pointer's captured pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneCapture {
    pub placement: PanePlacement,
    pub local: [f32; 2],
}

/// Arbitration decision for one pointer or scroll edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerRoute {
    /// Consumed by dockspace chrome, drag/resize gesture, or overflow popup.
    Dock,
    /// Delivered to an application pane at pane-local coordinates.
    Pane {
        item: ItemId,
        local: [f32; 2],
        raise_floating: Option<FloatingId>,
    },
    /// Blocked by an overlay, popup backdrop, or occluded clearance.
    Blocked,
}

/// Result of handling one pointer edge inside [`DockInputController`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DockInputOutcome {
    pub repaint: bool,
    pub close_outcome: Option<CloseOutcome>,
    pub focus_item: Option<ItemId>,
    pub manipulating: bool,
    /// Native window effects from an operation that also reports requested focus.
    pub window_effects: Vec<DockEffect>,
}

impl DockInputOutcome {
    fn take_effects(&mut self, dock: &mut Dockspace) {
        for effect in dock.drain_effects() {
            match effect {
                DockEffect::FocusItem { surface, item } if surface == dock.primary_surface() => {
                    self.focus_item = Some(item);
                }
                effect => self.window_effects.push(effect),
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PendingDrag {
    Tab {
        tabs_node: NodeId,
        key: TabKey,
        origin: LogicalPoint,
        grab_offset: LogicalPoint,
    },
    Tabs {
        tabs_node: NodeId,
        origin: LogicalPoint,
        grab_offset: LogicalPoint,
    },
    Floating {
        floating: FloatingId,
        origin: LogicalPoint,
        grab_offset: LogicalPoint,
        size: (f64, f64),
    },
}

impl PendingDrag {
    fn origin(self) -> LogicalPoint {
        match self {
            Self::Tab { origin, .. }
            | Self::Tabs { origin, .. }
            | Self::Floating { origin, .. } => origin,
        }
    }
}

/// Hostless pointer/gesture state machine driving [`Dockspace`] and [`DockChromeState`].
#[derive(Debug, Default)]
pub struct DockInputController {
    pending_drag: Option<PendingDrag>,
    primary_press: bool,
    middle_press: Option<MiddlePress>,
    last_drag_update: Option<DragUpdate>,
}

/// A button edge qualified by its physical pointer. A plain [`PointerButton`]
/// represents the default mouse and keeps single-pointer host routing unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DockPointerButton {
    pub device: InputDeviceId,
    pub pointer: PointerId,
    pub button: PointerButton,
}

impl From<PointerButton> for DockPointerButton {
    fn from(button: PointerButton) -> Self {
        Self {
            device: InputDeviceId::DEFAULT,
            pointer: PointerId::Mouse,
            button,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TabPress {
    tabs_node: NodeId,
    key: TabKey,
}

#[derive(Debug, Clone, Copy)]
struct MiddlePress {
    owner: DockPointerButton,
    surface: SurfaceId,
    tab: Option<TabPress>,
}

impl DockInputController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_active_gesture(&self, dock: &Dockspace) -> bool {
        self.primary_press || dock.has_active_gesture()
    }

    /// Handles a pointer button press on `surface`.
    /// Primary and middle presses routed to [`PointerRoute::Dock`] own their continuation.
    /// The host retains the physical press and forwards its move, release or cancel.
    #[allow(clippy::too_many_arguments)]
    pub fn pointer_down(
        &mut self,
        dock: &mut Dockspace,
        chrome: &mut DockChromeState,
        surface: &SolvedSurface,
        point: LogicalPoint,
        button: impl Into<DockPointerButton>,
        clearance: PointerClearance,
        metrics: &dyn LayoutMetrics,
    ) -> Result<(PointerRoute, DockInputOutcome), DockError> {
        let edge = button.into();
        let button = edge.button;
        if button == PointerButton::Middle && self.middle_press.is_some() {
            return Ok((PointerRoute::Blocked, DockInputOutcome::default()));
        }
        if clearance != PointerClearance::Unobstructed {
            return Ok((PointerRoute::Blocked, DockInputOutcome::default()));
        }
        let Some(hit) = surface.hit_test(point) else {
            return Ok((PointerRoute::Blocked, DockInputOutcome::default()));
        };

        let mut outcome = DockInputOutcome::default();
        if button != PointerButton::Primary {
            return match hit {
                SurfaceHit::Pane {
                    placement,
                    local,
                    background_floating,
                } => Ok((
                    PointerRoute::Pane {
                        item: placement.item,
                        local,
                        raise_floating: background_floating,
                    },
                    outcome,
                )),
                SurfaceHit::PopupBackdrop => {
                    outcome.repaint |= chrome.close_popup();
                    Ok((PointerRoute::Blocked, outcome))
                }
                hit if button == PointerButton::Middle => {
                    self.middle_press = Some(MiddlePress {
                        owner: edge,
                        surface: surface.surface(),
                        tab: tab_press(hit),
                    });
                    Ok((PointerRoute::Dock, outcome))
                }
                _ => Ok((PointerRoute::Dock, outcome)),
            };
        }
        if self.primary_press && !matches!(hit, SurfaceHit::Pane { .. } | SurfaceHit::PopupBackdrop)
        {
            return Ok((PointerRoute::Blocked, outcome));
        }

        let sid = surface.surface();
        let layout = surface.layout();
        if let Some(fid) = hit.background_floating() {
            outcome.repaint |= dock.bring_floating_to_front(sid, fid)?;
        }
        let routed: Result<_, DockError> = match hit {
            SurfaceHit::PopupRow { tabs_node, key } => {
                let changed = dock.select_tab(tabs_node, key)?;
                if !changed && let Some(strip) = surface.strip(tabs_node) {
                    chrome.ensure_tab_visible(tabs_node, key, strip);
                }
                chrome.close_popup();
                outcome.repaint = true;
                outcome.take_effects(dock);
                outcome.focus_item = outcome.focus_item.or_else(|| key.item());
                Ok((PointerRoute::Dock, outcome))
            }
            SurfaceHit::PopupBody { .. } => Ok((PointerRoute::Dock, outcome)),
            SurfaceHit::PopupBackdrop => {
                outcome.repaint = chrome.close_popup();
                Ok((PointerRoute::Blocked, outcome))
            }
            SurfaceHit::FloatingResize { floating, edge } => {
                chrome.close_popup();
                outcome.repaint |= dock.bring_floating_to_front(sid, floating)?;
                if dock
                    .begin_floating_resize(sid, floating, edge, point)
                    .is_ok()
                {
                    outcome.repaint = true;
                    outcome.manipulating = true;
                }
                Ok((PointerRoute::Dock, outcome))
            }
            SurfaceHit::FloatingTitle { floating } => {
                chrome.close_popup();
                let raised = dock.bring_floating_to_front(sid, floating)?;
                if let Some(fl) = layout.contained.iter().find(|f| f.id == floating) {
                    let grab_offset = LogicalPoint::new(
                        (point.x() - fl.outer_bounds.x()).max(0.0),
                        (point.y() - fl.outer_bounds.y()).max(0.0),
                    )
                    .unwrap_or(LogicalPoint::ZERO);
                    self.pending_drag = Some(PendingDrag::Floating {
                        floating,
                        origin: point,
                        grab_offset,
                        size: (fl.outer_bounds.width(), fl.outer_bounds.height()),
                    });
                    outcome.manipulating = true;
                    outcome.focus_item = outcome.focus_item.or_else(|| {
                        fl.tree
                            .panes
                            .iter()
                            .find(|pane| {
                                pane.layout_bounds.width() > 0.0
                                    && pane.layout_bounds.height() > 0.0
                            })
                            .or_else(|| fl.tree.panes.first())
                            .map(|pane| pane.item)
                    });
                }
                outcome.repaint |= raised || outcome.focus_item.is_some();
                Ok((PointerRoute::Dock, outcome))
            }
            SurfaceHit::FloatingBody { .. } => {
                outcome.repaint |= chrome.close_popup();
                Ok((PointerRoute::Dock, outcome))
            }
            SurfaceHit::EdgeDockResize { side } => {
                chrome.close_popup();
                if dock
                    .begin_edge_dock_resize(
                        sid,
                        side,
                        point,
                        layout.bounds,
                        layout.direction,
                        metrics,
                    )
                    .is_ok()
                {
                    outcome.repaint = true;
                    outcome.manipulating = true;
                }
                Ok((PointerRoute::Dock, outcome))
            }
            SurfaceHit::EdgeDockStrip {
                side,
                auto_collapsed,
            } => {
                chrome.close_popup();
                // Respect dockspace v0.3.0 contract: never flip persisted open intent on auto-collapsed strips.
                if !auto_collapsed && dock.toggle_edge_dock(sid, side).is_ok() {
                    outcome.repaint = true;
                }
                Ok((PointerRoute::Dock, outcome))
            }
            SurfaceHit::Junction { id, .. } => {
                chrome.close_popup();
                if dock
                    .begin_junction_resize(sid, id, point, layout.bounds, layout.direction, metrics)
                    .is_ok()
                {
                    outcome.repaint = true;
                    outcome.manipulating = true;
                }
                Ok((PointerRoute::Dock, outcome))
            }
            SurfaceHit::Splitter { id, .. } => {
                chrome.close_popup();
                if dock
                    .begin_splitter_resize(sid, id, point, layout.bounds, layout.direction, metrics)
                    .is_ok()
                {
                    outcome.repaint = true;
                    outcome.manipulating = true;
                }
                Ok((PointerRoute::Dock, outcome))
            }
            SurfaceHit::TabStrip { tabs_node, hit, .. } => match hit {
                TabStripHit::TabBody(key) => {
                    chrome.close_popup();
                    let changed = dock.select_tab(tabs_node, key)?;
                    let scrolled = !changed
                        && surface
                            .strip(tabs_node)
                            .is_some_and(|strip| chrome.ensure_tab_visible(tabs_node, key, strip));
                    let grab_offset = surface
                        .strip(tabs_node)
                        .and_then(|s| s.tabs.iter().find(|t| t.key == key))
                        .and_then(|t| {
                            LogicalPoint::new(
                                (point.x() - t.full_bounds.x()).max(0.0),
                                (point.y() - t.full_bounds.y()).max(0.0),
                            )
                            .ok()
                        })
                        .unwrap_or(LogicalPoint::ZERO);
                    self.pending_drag = Some(PendingDrag::Tab {
                        tabs_node,
                        key,
                        origin: point,
                        grab_offset,
                    });
                    outcome.repaint |= changed || scrolled;
                    outcome.take_effects(dock);
                    outcome.focus_item = outcome.focus_item.or_else(|| key.item());
                    outcome.manipulating = true;
                    Ok((PointerRoute::Dock, outcome))
                }
                TabStripHit::TabClose(key) => {
                    close_tab_key(dock, chrome, key, &mut outcome)?;
                    Ok((PointerRoute::Dock, outcome))
                }
                TabStripHit::ScrollBackward => {
                    chrome.close_popup();
                    if let Some(strip) = surface.strip(tabs_node) {
                        outcome.repaint |=
                            chrome.scroll_tab_strip(tabs_node, -TAB_SCROLL_STEP_PX, strip);
                    }
                    Ok((PointerRoute::Blocked, outcome))
                }
                TabStripHit::ScrollForward => {
                    chrome.close_popup();
                    if let Some(strip) = surface.strip(tabs_node) {
                        outcome.repaint |=
                            chrome.scroll_tab_strip(tabs_node, TAB_SCROLL_STEP_PX, strip);
                    }
                    Ok((PointerRoute::Blocked, outcome))
                }
                TabStripHit::OverflowMenu => {
                    if chrome.open_popup_node() == Some(tabs_node) {
                        chrome.close_popup();
                    } else if let Some(anchor) = surface
                        .strip(tabs_node)
                        .and_then(|s| s.overflow_menu.or(Some(s.header_bounds)))
                    {
                        chrome.open_popup(tabs_node, anchor);
                    }
                    outcome.repaint = true;
                    Ok((PointerRoute::Dock, outcome))
                }
                TabStripHit::EmptySpace => {
                    chrome.close_popup();
                    let grab_offset = surface
                        .strip(tabs_node)
                        .and_then(|s| {
                            LogicalPoint::new(
                                (point.x() - s.header_bounds.x()).max(0.0),
                                (point.y() - s.header_bounds.y()).max(0.0),
                            )
                            .ok()
                        })
                        .unwrap_or(LogicalPoint::ZERO);
                    self.pending_drag = Some(PendingDrag::Tabs {
                        tabs_node,
                        origin: point,
                        grab_offset,
                    });
                    outcome.manipulating = true;
                    Ok((PointerRoute::Dock, outcome))
                }
            },
            SurfaceHit::Pane {
                placement,
                local,
                background_floating,
            } => Ok((
                PointerRoute::Pane {
                    item: placement.item,
                    local,
                    raise_floating: background_floating,
                },
                outcome,
            )),
        };
        let (route, outcome) = routed?;
        if route == PointerRoute::Dock {
            self.primary_press = true;
        }
        Ok((route, outcome))
    }

    /// Advances an active or pending drag/resize gesture on pointer motion.
    #[allow(clippy::too_many_arguments)]
    pub fn pointer_move(
        &mut self,
        dock: &mut Dockspace,
        _chrome: &mut DockChromeState,
        surface: &SolvedSurface,
        point: LogicalPoint,
        modifiers: DragModifiers,
        now: Duration,
        metrics: &dyn LayoutMetrics,
    ) -> Result<DockInputOutcome, DockError> {
        self.pointer_move_on_desktop(dock, surface, point, modifiers, now, metrics, None)
    }

    /// Advances the same gesture using a desktop observation supplied by a native host.
    #[allow(clippy::too_many_arguments)]
    pub fn pointer_move_on_desktop(
        &mut self,
        dock: &mut Dockspace,
        surface: &SolvedSurface,
        point: LogicalPoint,
        modifiers: DragModifiers,
        now: Duration,
        metrics: &dyn LayoutMetrics,
        desktop: Option<DesktopDragInput>,
    ) -> Result<DockInputOutcome, DockError> {
        let mut outcome = DockInputOutcome::default();
        if let Some(pending) = self.pending_drag {
            let origin = pending.origin();
            let dist = (point.x() - origin.x()).hypot(point.y() - origin.y());
            if dist < DRAG_THRESHOLD_PX {
                outcome.manipulating = true;
                return Ok(outcome);
            }
            self.pending_drag = None;
            let sid = surface.surface();
            match pending {
                PendingDrag::Tab {
                    tabs_node,
                    key,
                    grab_offset,
                    ..
                } => {
                    if dock
                        .begin_drag(
                            DragSource::Tab {
                                tabs: tabs_node,
                                key,
                            },
                            sid,
                            grab_offset,
                            None,
                        )
                        .is_err()
                    {
                        return Ok(outcome);
                    }
                }
                PendingDrag::Tabs {
                    tabs_node,
                    grab_offset,
                    ..
                } => {
                    if dock
                        .begin_drag(DragSource::Tabs(tabs_node), sid, grab_offset, None)
                        .is_err()
                    {
                        return Ok(outcome);
                    }
                }
                PendingDrag::Floating {
                    floating,
                    origin,
                    grab_offset,
                    size,
                } => {
                    let started = if dock.policy().allow_docking && !dock.policy().locked {
                        dock.begin_drag(
                            DragSource::Floating(floating),
                            sid,
                            grab_offset,
                            Some(size),
                        )
                        .is_ok()
                            || dock.begin_floating_move(sid, floating, origin).is_ok()
                    } else {
                        dock.begin_floating_move(sid, floating, origin).is_ok()
                    };
                    if !started {
                        self.primary_press = false;
                        return Ok(outcome);
                    }
                }
            }
        }

        if dock.is_resizing() {
            let changed = dock.update_resize(point, metrics)?;
            outcome.repaint = changed;
            outcome.manipulating = true;
            return Ok(outcome);
        }

        if dock.is_dragging() {
            let layout = surface.layout();
            let tab_point = desktop.as_ref().map_or(Some(point), |desktop| {
                desktop.hovered_local_pos.filter(|_| {
                    desktop.hovered_surface == Some(surface.surface())
                        && !desktop.over_foreign_window
                })
            });
            let update = DragUpdate {
                surface: Some(surface.surface()),
                local_pos: Some(point),
                surface_bounds: Some(layout.bounds),
                direction: layout.direction,
                tab_slot: tab_point.and_then(|point| surface.tab_drop_slot_at(point)),
                modifiers,
                now,
                desktop,
            };
            let _ = dock.update_drag(&update, metrics)?;
            self.last_drag_update = Some(update);
            outcome.repaint = true;
            outcome.manipulating = true;
            return Ok(outcome);
        }

        Ok(outcome)
    }

    /// Commits an active drag/resize or a matching middle-button tab press on release.
    pub fn pointer_up(
        &mut self,
        dock: &mut Dockspace,
        chrome: &mut DockChromeState,
        surface: &SolvedSurface,
        point: LogicalPoint,
        button: impl Into<DockPointerButton>,
        metrics: &dyn LayoutMetrics,
    ) -> Result<DockInputOutcome, DockError> {
        let mut outcome = DockInputOutcome::default();
        let edge = button.into();
        let button = edge.button;
        if button == PointerButton::Middle {
            if let Some(press) = self.middle_press.take_if(|press| press.owner == edge)
                && press.surface == surface.surface()
                && let Some(tab) = press.tab
                && surface.hit_test(point).and_then(tab_press) == Some(tab)
            {
                close_tab_key(dock, chrome, tab.key, &mut outcome)?;
            }
            return Ok(outcome);
        }
        if button != PointerButton::Primary || !self.primary_press {
            return Ok(outcome);
        }
        self.primary_press = false;
        if self.pending_drag.take().is_some() {
            return Ok(outcome);
        }
        if dock.is_resizing() {
            if let Err(error) = dock.update_resize(point, metrics) {
                dock.cancel_resize();
                return Err(error);
            }
            outcome.repaint = dock.commit_resize()?;
            return Ok(outcome);
        }
        if dock.is_dragging() {
            let (modifiers, now, desktop) = self.last_drag_update.take().map_or_else(
                || (DragModifiers::default(), Duration::ZERO, None),
                |last| {
                    let current =
                        last.surface == Some(surface.surface()) && last.local_pos == Some(point);
                    (last.modifiers, last.now, last.desktop.filter(|_| current))
                },
            );
            let update = self
                .pointer_move_on_desktop(dock, surface, point, modifiers, now, metrics, desktop);
            self.last_drag_update = None;
            if let Err(error) = update {
                dock.cancel_drag();
                return Err(error);
            }
            let _ = dock.commit_drag()?;
            outcome.repaint = true;
            outcome.take_effects(dock);
            return Ok(outcome);
        }
        Ok(outcome)
    }

    /// Routes scroll events to tab-strip / popup scrolling or down to the underlying pane.
    pub fn pointer_scroll(
        &mut self,
        chrome: &mut DockChromeState,
        surface: &SolvedSurface,
        point: LogicalPoint,
        delta: [f32; 2],
        clearance: PointerClearance,
    ) -> (PointerRoute, bool) {
        if clearance != PointerClearance::Unobstructed {
            return (PointerRoute::Blocked, false);
        }
        let Some(hit) = surface.hit_test(point) else {
            return (PointerRoute::Blocked, false);
        };
        match hit {
            SurfaceHit::PopupRow { .. } | SurfaceHit::PopupBody { .. } => {
                let repaint = surface
                    .popup()
                    .is_some_and(|p| chrome.scroll_popup(f64::from(delta[1]), &p.menu));
                (PointerRoute::Dock, repaint)
            }
            SurfaceHit::PopupBackdrop => (PointerRoute::Blocked, false),
            SurfaceHit::TabStrip { tabs_node, .. } => {
                let primary = if delta[0].abs() >= delta[1].abs() {
                    delta[0]
                } else {
                    delta[1]
                };
                let repaint = surface.strip(tabs_node).is_some_and(|strip| {
                    chrome.scroll_tab_strip(tabs_node, f64::from(primary), strip)
                });
                (PointerRoute::Dock, repaint)
            }
            SurfaceHit::Pane {
                placement,
                local,
                background_floating,
            } => (
                PointerRoute::Pane {
                    item: placement.item,
                    local,
                    raise_floating: background_floating,
                },
                false,
            ),
            _ => (PointerRoute::Dock, false),
        }
    }

    /// Drops a pending middle-button close when its pointer leaves the surface.
    pub fn pointer_leave(&mut self, surface: SurfaceId) {
        self.pointer_leave_for(surface, InputDeviceId::DEFAULT, PointerId::Mouse);
    }

    /// Drops the pending middle press only for the device and pointer leaving the surface.
    pub fn pointer_leave_for(
        &mut self,
        surface: SurfaceId,
        device: InputDeviceId,
        pointer: PointerId,
    ) {
        if self.middle_press.is_some_and(|press| {
            press.surface == surface
                && press.owner.device == device
                && press.owner.pointer == pointer
        }) {
            self.middle_press = None;
        }
    }

    /// Cancels all pending and active dock gestures and closes any overflow popup.
    /// Call on pointer cancellation or window blur.
    pub fn cancel(&mut self, dock: &mut Dockspace, chrome: &mut DockChromeState) -> bool {
        self.pending_drag = None;
        self.last_drag_update = None;
        let had = std::mem::take(&mut self.primary_press)
            | self.middle_press.take().is_some()
            | dock.has_active_gesture();
        dock.cancel_all_gestures();
        let closed_popup = chrome.close_popup();
        had || closed_popup
    }

    /// Polls native dwell-to-activate-tab timers during active drags.
    pub fn poll_timers(&mut self, dock: &mut Dockspace, now: Duration) -> bool {
        dock.poll_timers(now)
    }
}

fn tab_press(hit: SurfaceHit) -> Option<TabPress> {
    let SurfaceHit::TabStrip {
        tabs_node,
        hit: TabStripHit::TabBody(key) | TabStripHit::TabClose(key),
        ..
    } = hit
    else {
        return None;
    };
    Some(TabPress { tabs_node, key })
}

/// Hostless hover-dwell tracker that spring-loads inactive dock tabs during an external drag.
///
/// The caller supplies frame delta `dt` and active drag state so this stays hostless
/// (`wasm32`-clean, zero ambient clocks).
#[derive(Debug, Clone)]
pub struct TabSpringLoad {
    delay: Duration,
    hovered: Option<ItemId>,
    elapsed: Duration,
    fired: bool,
}

impl Default for TabSpringLoad {
    fn default() -> Self {
        Self::new(Duration::from_millis(400))
    }
}

impl TabSpringLoad {
    pub fn new(delay: Duration) -> Self {
        Self {
            delay,
            hovered: None,
            elapsed: Duration::ZERO,
            fired: false,
        }
    }

    /// Resets dwell tracking (for example when a drag ends or is cancelled).
    pub fn reset(&mut self) {
        self.hovered = None;
        self.elapsed = Duration::ZERO;
        self.fired = false;
    }

    /// Advances dwell timing against the solved tab headers.
    ///
    /// Returns `Some(item)` once when an active drag hovers an unselected item tab for `delay`.
    pub fn update(
        &mut self,
        surface: &SolvedSurface,
        dragging: bool,
        point: Option<[f32; 2]>,
        dt: Duration,
    ) -> Option<ItemId> {
        if !dragging {
            self.reset();
            return None;
        }
        let target = point
            .and_then(|pos| surface.tab_at(pos))
            .filter(|tab| !tab.selected)
            .and_then(|tab| tab.item);
        let Some(item) = target else {
            self.reset();
            return None;
        };
        if self.hovered != Some(item) {
            self.hovered = Some(item);
            self.elapsed = dt;
            self.fired = false;
        } else if !self.fired {
            self.elapsed = self.elapsed.saturating_add(dt);
        }
        if !self.fired && self.elapsed >= self.delay {
            self.fired = true;
            return Some(item);
        }
        None
    }
}

/// Activates `item` inside `dock`, selecting every enclosing tab and opening collapsed edge docks.
pub fn activate_tab(dock: &mut Dockspace, item: ItemId) -> Result<bool, DockError> {
    dock.activate_item(item)
}

fn close_tab_key(
    dock: &mut Dockspace,
    chrome: &mut DockChromeState,
    key: TabKey,
    outcome: &mut DockInputOutcome,
) -> Result<(), DockError> {
    outcome.repaint |= chrome.close_popup();
    let scope = match key {
        TabKey::Item(item) => CloseScope::Item(item),
        TabKey::Layout(node) => CloseScope::Node(node),
    };
    let close_outcome = dock.request_close(scope)?;
    outcome.repaint |= !matches!(close_outcome, CloseOutcome::Vetoed);
    outcome.close_outcome = Some(close_outcome);
    outcome.take_effects(dock);
    Ok(())
}
