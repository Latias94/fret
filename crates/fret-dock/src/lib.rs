//! Hostless docking graph and multi-viewport presentation protocol.

#![forbid(unsafe_code)]

mod drag;

pub use drag::{
    DockRect, DragSession, DropTarget, DropViewport, GhostPreview, PaneHit, resolve_drop_target,
};

use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

macro_rules! records {
    ($($item:item)*) => { $($item)* };
}

macro_rules! accessors {
    ($($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:tt)*) -> $ret:ty = $body:expr;)*) => {
        $($(#[$attr])* $vis fn $name($($arg)*) -> $ret { $body })*
    };
}

records! {
    /// Logical surface identity retained across native window presentations.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct SurfaceId(pub u64);

    /// Physical window lifetime identity. Assign a fresh ID when creating a native window.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct HostWindowId(pub u64);

    /// Authority to report the terminal result of one proposed destination frame.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct PresentationTicket {
        target: HostWindowId, generation: u64,
    }
    impl PresentationTicket {
        pub const fn target(self) -> HostWindowId { self.target }
    }
}

impl SurfaceId {
    pub const ROOT: Self = Self(1);
}

impl HostWindowId {
    pub const PRIMARY: Self = Self(1);
}

/// The axis along which a pane is divided: left/right or top/bottom, respectively.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

/// One step in the path from a window's root to a split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitBranch {
    First,
    Second,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockEdge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum DockPlacement {
    /// Append to the active pane, or to an empty destination.
    #[default]
    Tab,
    /// Append to the specified pane, independently of the window's active pane.
    CenterTab {
        anchor: SurfaceId,
    },
    Before(SurfaceId),
    After(SurfaceId),
    /// Split the anchor's pane. `ratio` is the new pane's fraction along the split axis.
    Split {
        anchor: SurfaceId,
        edge: DockEdge,
        ratio: f32,
    },
    /// Split the docked root inside any contained floating layer.
    OuterEdge {
        edge: DockEdge,
        ratio: f32,
    },
    /// Create a frontmost floating pane in the destination container.
    ContainedFloating {
        bounds: DockRect,
        container: DockRect,
    },
}

/// A window's committed pane tree with session-local surface IDs.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkspaceLayout {
    Split {
        axis: SplitAxis,
        /// The first pane's fraction along `axis`, strictly between zero and one.
        ratio: f32,
        first: Box<WorkspaceLayout>,
        second: Box<WorkspaceLayout>,
    },
    Tabs {
        surfaces: Vec<SurfaceId>,
        active: Option<SurfaceId>,
    },
    /// The window root with contained panes ordered back to front.
    ContainedFloating {
        docked: Box<Self>,
        floating: Vec<FloatingPane>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct FloatingPane {
    pub bounds: DockRect,
    pub layout: WorkspaceLayout,
}

impl Default for WorkspaceLayout {
    fn default() -> Self {
        Self::Tabs {
            surfaces: Vec::new(),
            active: None,
        }
    }
}

impl WorkspaceLayout {
    /// Visits surfaces in pane order (first before second) and then in tab order.
    pub fn surfaces(&self) -> impl Iterator<Item = SurfaceId> + '_ {
        let mut next = Some(self);
        let mut rest = Vec::new();
        let mut tabs = [].iter().copied();
        std::iter::from_fn(move || {
            loop {
                if let Some(surface) = tabs.next() {
                    return Some(surface);
                }
                match next.take().or_else(|| rest.pop())? {
                    Self::Tabs { surfaces, .. } => tabs = surfaces.iter().copied(),
                    Self::Split { first, second, .. } => {
                        next = Some(first.as_ref());
                        rest.push(second.as_ref());
                    }
                    Self::ContainedFloating { docked, floating } => {
                        next = Some(docked);
                        rest.extend(floating.iter().rev().map(|pane| &pane.layout));
                    }
                }
            }
        })
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Tabs { surfaces, .. } if surfaces.is_empty())
    }

    /// Returns the tab pane containing the anchor, including within a floating pane.
    pub fn pane(&self, anchor: SurfaceId) -> Option<&Self> {
        match self {
            Self::Tabs { surfaces, .. } => surfaces.contains(&anchor).then_some(self),
            Self::Split { first, second, .. } => first.pane(anchor).or_else(|| second.pane(anchor)),
            Self::ContainedFloating { docked, floating } => docked
                .pane(anchor)
                .or_else(|| floating.iter().find_map(|pane| pane.layout.pane(anchor))),
        }
    }

    fn pane_mut(&mut self, anchor: SurfaceId) -> Option<&mut Self> {
        match self {
            Self::Tabs { surfaces, .. } => surfaces.contains(&anchor).then_some(self),
            Self::Split { first, second, .. } => {
                first.pane_mut(anchor).or_else(|| second.pane_mut(anchor))
            }
            Self::ContainedFloating { docked, floating } => docked.pane_mut(anchor).or_else(|| {
                floating
                    .iter_mut()
                    .find_map(|pane| pane.layout.pane_mut(anchor))
            }),
        }
    }

    fn docked_mut(&mut self) -> &mut Self {
        match self {
            Self::ContainedFloating { docked, .. } => docked,
            layout => layout,
        }
    }

    fn docked_root(&self) -> &Self {
        match self {
            Self::ContainedFloating { docked, .. } => docked,
            layout => layout,
        }
    }

    fn floating_mut(&mut self, anchor: SurfaceId) -> Option<(&mut Vec<FloatingPane>, usize)> {
        let Self::ContainedFloating { floating, .. } = self else {
            return None;
        };
        let index = floating
            .iter()
            .position(|pane| pane.layout.pane(anchor).is_some())?;
        Some((floating, index))
    }

    fn push_floating(&mut self, pane: FloatingPane) {
        match self {
            Self::ContainedFloating { floating, .. } => floating.push(pane),
            layout => {
                *layout = Self::ContainedFloating {
                    docked: Box::new(std::mem::take(layout)),
                    floating: vec![pane],
                };
            }
        }
    }

    fn snapshot(&self, keys: &HashMap<SurfaceId, &str>) -> Option<SavedPaneLayout> {
        Some(match self {
            Self::Tabs { surfaces, active } => {
                let panels: Vec<_> = surfaces
                    .iter()
                    .filter_map(|surface| keys.get(surface).copied())
                    .map(str::to_owned)
                    .collect();
                let active = active
                    .and_then(|surface| keys.get(&surface).copied())
                    .map(str::to_owned)
                    .or_else(|| panels.first().cloned())?;
                SavedPaneLayout::Tabs {
                    panels,
                    active: Some(active),
                }
            }
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => match (first.snapshot(keys), second.snapshot(keys)) {
                (Some(first), Some(second)) => SavedPaneLayout::Split {
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                },
                (first, second) => return first.or(second),
            },
            Self::ContainedFloating { docked, floating } => {
                let docked = docked.snapshot(keys);
                let floating: Vec<_> = floating
                    .iter()
                    .filter_map(|pane| {
                        Some(SavedFloatingPane {
                            bounds: pane.bounds,
                            layout: pane.layout.snapshot(keys)?,
                        })
                    })
                    .collect();
                if floating.is_empty() {
                    return docked;
                }
                SavedPaneLayout::ContainedFloating {
                    docked: Box::new(docked.unwrap_or_else(SavedPaneLayout::empty_tabs)),
                    floating,
                }
            }
        })
    }

    fn restore_recency(&self, recency: &mut Vec<SurfaceId>) {
        match self {
            Self::Tabs { surfaces, active } => {
                recency.extend(surfaces.iter().rev().filter(|&&tab| Some(tab) != *active));
                recency.extend(active);
            }
            Self::Split { first, second, .. } => {
                second.restore_recency(recency);
                first.restore_recency(recency);
            }
            Self::ContainedFloating { docked, floating } => {
                for pane in floating {
                    pane.layout.restore_recency(recency);
                }
                docked.restore_recency(recency);
            }
        }
    }

    fn remove(&mut self, surface: SurfaceId, recency: &[SurfaceId]) -> bool {
        match self {
            Self::Tabs { surfaces, active } => {
                let Some(index) = surfaces.iter().position(|&tab| tab == surface) else {
                    return false;
                };
                surfaces.remove(index);
                if *active == Some(surface) {
                    *active = recency
                        .iter()
                        .rev()
                        .find(|tab| surfaces.contains(tab))
                        .copied();
                }
            }
            Self::Split { first, second, .. } => {
                if !first.remove(surface, recency) && !second.remove(surface, recency) {
                    return false;
                }
                if first.is_empty() {
                    *self = std::mem::take(second.as_mut());
                } else if second.is_empty() {
                    *self = std::mem::take(first.as_mut());
                }
            }
            Self::ContainedFloating { docked, floating } => {
                if !docked.remove(surface, recency) {
                    let Some(index) = floating
                        .iter_mut()
                        .position(|pane| pane.layout.remove(surface, recency))
                    else {
                        return false;
                    };
                    if floating[index].layout.is_empty() {
                        floating.remove(index);
                    }
                }
                if floating.is_empty() {
                    *self = std::mem::take(docked.as_mut());
                }
            }
        }
        true
    }

    fn place(
        &mut self,
        placement: DockPlacement,
        anchor: Option<SurfaceId>,
        bindings: &[BindingChange],
        selected: SurfaceId,
    ) {
        let incoming = bindings.iter().map(|binding| binding.surface);
        let new_tabs = || Self::Tabs {
            surfaces: incoming.clone().collect(),
            active: Some(selected),
        };
        if let DockPlacement::ContainedFloating { bounds, .. } = placement {
            self.push_floating(FloatingPane {
                bounds,
                layout: new_tabs(),
            });
            return;
        }
        let pane = match anchor {
            Some(anchor) => self.pane_mut(anchor).expect("reserved anchor pane"),
            None => self.docked_mut(),
        };
        if let DockPlacement::Split { edge, ratio, .. } | DockPlacement::OuterEdge { edge, ratio } =
            placement
        {
            if pane.is_empty() {
                *pane = new_tabs();
                return;
            }
            let retained = Box::new(std::mem::take(pane));
            let inserted = Box::new(new_tabs());
            let (axis, before) = match edge {
                DockEdge::Left => (SplitAxis::Horizontal, true),
                DockEdge::Right => (SplitAxis::Horizontal, false),
                DockEdge::Top => (SplitAxis::Vertical, true),
                DockEdge::Bottom => (SplitAxis::Vertical, false),
            };
            let (first, second, ratio) = if before {
                (inserted, retained, ratio)
            } else {
                (retained, inserted, 1.0 - ratio)
            };
            *pane = Self::Split {
                axis,
                ratio,
                first,
                second,
            };
        } else if let Self::Tabs { surfaces, active } = pane {
            let index = match placement {
                DockPlacement::Before(anchor) | DockPlacement::After(anchor) => {
                    surfaces
                        .iter()
                        .position(|&tab| tab == anchor)
                        .expect("reserved tab anchor")
                        + usize::from(matches!(placement, DockPlacement::After(_)))
                }
                _ => surfaces.len(),
            };
            drop(surfaces.splice(index..index, incoming));
            *active = Some(selected);
        }
    }
}

pub const WORKSPACE_LAYOUT_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowMode {
    Windowed,
    Maximized,
    Fullscreen,
}

/// Window placement supplied by the native host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub mode: WindowMode,
    /// Client size in native logical pixels.
    pub size: [u32; 2],
    /// Desktop position, in logical points on macOS and physical pixels elsewhere.
    /// This is the client origin on macOS and the outer window origin elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[i32; 2]>,
}

/// Available window placement bounds on a live monitor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorBounds {
    /// Work area origin in the same desktop units as [`WindowGeometry::position`].
    pub position: [i32; 2],
    /// Work area extent in desktop units.
    pub size: [u32; 2],
    /// Desktop units per native logical pixel. Use `1.0` on macOS.
    pub scale_factor: f64,
    pub primary: bool,
}

impl MonitorBounds {
    fn distance_squared(&self, position: [i32; 2]) -> i128 {
        (0..2)
            .map(|axis| {
                let start = i64::from(self.position[axis]);
                let end = start + i64::from(self.size[axis]) - 1;
                let point = i64::from(position[axis]);
                i128::from(point - point.clamp(start, end)).pow(2)
            })
            .sum()
    }
}

impl WindowGeometry {
    pub fn clamped(mut self, monitors: &[MonitorBounds]) -> (Self, Option<usize>) {
        self.size = self.size.map(|extent| extent.max(1));
        let Some((index, monitor)) = monitors
            .iter()
            .enumerate()
            .filter(|(_, monitor)| {
                monitor.scale_factor.is_finite()
                    && monitor.scale_factor > 0.0
                    && monitor
                        .size
                        .iter()
                        .all(|&extent| f64::from(extent) >= monitor.scale_factor.round().max(1.0))
            })
            .min_by_key(|(_, monitor)| {
                let distance = self
                    .position
                    .map_or(0, |position| monitor.distance_squared(position));
                (distance, !monitor.primary)
            })
        else {
            return (self, None);
        };

        for (extent, limit) in self.size.iter_mut().zip(monitor.size) {
            let logical_limit = (f64::from(limit) / monitor.scale_factor).floor() as u32;
            *extent = (*extent).min(logical_limit.max(1));
        }
        self.position = Some(std::array::from_fn(|axis| {
            let desktop_extent = (f64::from(self.size[axis]) * monitor.scale_factor).round() as u32;
            let start = i64::from(monitor.position[axis]);
            let room = monitor.size[axis].saturating_sub(desktop_extent.max(1));
            let end = (start + i64::from(room)).min(i64::from(i32::MAX));
            self.position.map_or(start + (end - start) / 2, |position| {
                i64::from(position[axis]).clamp(start, end)
            }) as i32
        }));
        (self, Some(index))
    }
}

/// A cold-start snapshot. The first window is primary and subsequent windows float.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWorkspaceLayout {
    pub schema_version: u32,
    pub windows: Vec<SavedWindowLayout>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWindowLayout {
    pub layout: SavedPaneLayout,
    /// The key of the window's most recently active panel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    #[serde(flatten)]
    pub geometry: WindowGeometry,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedPaneLayout {
    Split {
        axis: SplitAxis,
        /// The first pane's fraction along `axis`.
        ratio: f32,
        first: Box<Self>,
        second: Box<Self>,
    },
    Tabs {
        panels: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active: Option<String>,
    },
    ContainedFloating {
        docked: Box<Self>,
        /// Back-to-front stacking order in window-local logical pixels.
        floating: Vec<SavedFloatingPane>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedFloatingPane {
    pub bounds: DockRect,
    pub layout: SavedPaneLayout,
}

impl SavedPaneLayout {
    fn empty_tabs() -> Self {
        Self::Tabs {
            panels: Vec::new(),
            active: None,
        }
    }

    fn restore_window<'key>(
        &'key self,
        container: DockRect,
        window_active: Option<&str>,
        window_selection: &mut Option<SurfaceId>,
        resolve: &mut impl FnMut(&'key str) -> Option<SurfaceId>,
    ) -> Option<WorkspaceLayout> {
        let Self::ContainedFloating { docked, floating } = self else {
            return self.restore(window_active, window_selection, resolve);
        };
        let docked = docked.restore(window_active, window_selection, resolve);
        let floating: Vec<_> = floating
            .iter()
            .filter_map(|pane| {
                Some(FloatingPane {
                    bounds: pane.bounds.clamped(container).unwrap_or(container),
                    layout: pane
                        .layout
                        .restore(window_active, window_selection, resolve)?,
                })
            })
            .collect();
        if floating.is_empty() {
            return docked;
        }
        Some(WorkspaceLayout::ContainedFloating {
            docked: Box::new(docked.unwrap_or_default()),
            floating,
        })
    }

    fn restore<'key>(
        &'key self,
        window_active: Option<&str>,
        window_selection: &mut Option<SurfaceId>,
        resolve: &mut impl FnMut(&'key str) -> Option<SurfaceId>,
    ) -> Option<WorkspaceLayout> {
        Some(match self {
            Self::Tabs { panels, active } => {
                let mut was_active_pane = false;
                let mut window_tab = None;
                let mut pane_tab = None;
                let surfaces: Vec<_> = panels
                    .iter()
                    .filter_map(|key| {
                        let was_active_tab = window_active == Some(key.as_str());
                        was_active_pane |= was_active_tab;
                        let surface = resolve(key)?;
                        if was_active_tab {
                            window_tab = Some(surface);
                        } else if active.as_ref() == Some(key) {
                            pane_tab = Some(surface);
                        }
                        Some(surface)
                    })
                    .collect();
                let active = window_tab
                    .or(pane_tab)
                    .or_else(|| surfaces.first().copied())?;
                if was_active_pane && window_selection.is_none() {
                    *window_selection = Some(active);
                }
                WorkspaceLayout::Tabs {
                    surfaces,
                    active: Some(active),
                }
            }
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => match (
                first.restore(window_active, window_selection, resolve),
                second.restore(window_active, window_selection, resolve),
            ) {
                (Some(first), Some(second)) => WorkspaceLayout::Split {
                    axis: *axis,
                    ratio: if valid_split_ratio(*ratio) {
                        *ratio
                    } else {
                        0.5
                    },
                    first: Box::new(first),
                    second: Box::new(second),
                },
                (first, second) => return first.or(second),
            },
            Self::ContainedFloating { .. } => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceLayoutError {
    #[error("unsupported workspace layout schema version {found} (expected {supported})")]
    UnsupportedVersion { found: u32, supported: u32 },
    #[error("workspace layout can only be restored before docking starts")]
    AlreadyStarted,
}

records! {
    /// The host's terminal result for the ticket's actual presentation window.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PresentationReceipt {
        Presented(HostWindowId), Dropped(HostWindowId),
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct BindingChange {
        pub surface: SurfaceId, pub source: Option<HostWindowId>,
    }
    #[derive(Debug, PartialEq, Eq)]
    pub enum PresentationOutcome {
        Presented {
            /// Whether this presentation admitted the destination window.
            first_live: bool,
            bindings: Vec<BindingChange>,
        },
        Dropped,
    }
    /// Host proof of occlusion for the current pointer event and placement.
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub enum PointerClearance {
        Unobstructed, Obstructed,
        #[default]
        Unknown,
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SetPointerPassthrough {
        window: HostWindowId, generation: u64, enabled: bool,
    }
    impl SetPointerPassthrough {
        pub const fn window(self) -> HostWindowId { self.window }
        pub const fn enabled(self) -> bool { self.enabled }
    }
}

impl PointerClearance {
    /// Name used by the original native host protocol.
    #[allow(non_upper_case_globals)]
    pub const Blocked: Self = Self::Obstructed;
}

/// Role of a logical surface when publishing workspace document context.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceRole {
    #[default]
    Document,
    Utility,
}

/// The most recently active document and an anchor into its current pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveDocumentPane {
    pub window: HostWindowId,
    pub surface: SurfaceId,
}

/// Both policies retain the same logical surface, scroll state, drafts and focus identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffPolicy {
    /// Keep composition attached to the retained focus target in the same window.
    KeepComposition,
    /// Release the source's native IME session and resume the retained preedit at the destination.
    TransferComposition,
}

/// Host instructions for moving an existing surface without remounting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceMoveReceipt {
    pub surface: SurfaceId,
    pub source: HostWindowId,
    pub target: HostWindowId,
    pub policy: HandoffPolicy,
}

records! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PointerPassthroughAck {
        Applied, Failed,
    }
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub enum PointerPassthrough {
        #[default]
        Disabled, Enabled, Pending(SetPointerPassthrough), Unknown,
    }
    /// A deferred request to close the complete committed roster in a physical window.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ClosePlan {
        window: HostWindowId, generation: u64, surfaces: Vec<SurfaceId>,
    }
    impl ClosePlan {
        pub const fn window(&self) -> HostWindowId { self.window }
        pub fn surfaces(&self) -> &[SurfaceId] { &self.surfaces }
    }
}

records! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum CloseDecision {
        Allow, Cancel, Defer,
    }
    /// Approval removes the roster together and allows the window to proceed to retirement.
    #[derive(Debug, PartialEq, Eq)]
    pub enum CloseOutcome {
        Approved(Vec<SurfaceId>), Rejected,
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RetirementTicket {
        window: HostWindowId, generation: u64,
    }
    impl RetirementTicket {
        pub const fn window(self) -> HostWindowId { self.window }
    }
}

records! {
    #[derive(Debug, Default, PartialEq, Eq)]
    enum WindowPhase {
        #[default]
        Staged, Live, Closing, Retiring(RetirementTicket),
    }
    #[derive(Debug, Default)]
    struct WindowState {
        phase: WindowPhase, layout: WorkspaceLayout, recency: Vec<SurfaceId>,
        container: Option<DockRect>,
        presentation: Option<PresentationTicket>, close: Option<u64>,
        passthrough: PointerPassthrough,
    }
}

impl WindowState {
    accessors! {
        fn interactive(&self) -> bool = matches!(self.phase, WindowPhase::Staged | WindowPhase::Live);
        fn accepts_presentation(&self) -> bool = self.interactive() && self.presentation.is_none();
    }

    fn reserve_presentation(&mut self, ticket: PresentationTicket) {
        self.presentation = Some(ticket);
        self.close = None;
    }

    fn mark_recent(&mut self, surface: SurfaceId) {
        if self.recency.last() != Some(&surface) {
            self.recency.retain(|&tab| tab != surface);
            self.recency.push(surface);
        }
    }

    fn remove(&mut self, surface: SurfaceId) {
        self.recency.retain(|&tab| tab != surface);
        self.layout.remove(surface, &self.recency);
    }

    fn commit_placement(&mut self, target: HostWindowId, presentation: &Presentation) {
        let Presentation {
            bindings,
            placement,
            anchor,
            ..
        } = presentation;
        let placement = match (*placement, self.container) {
            (DockPlacement::ContainedFloating { bounds, .. }, Some(container)) => {
                DockPlacement::ContainedFloating {
                    bounds: bounds.clamped(container).unwrap_or(container),
                    container,
                }
            }
            (placement, _) => placement,
        };
        let selected = bindings[0].surface;
        for binding in bindings
            .iter()
            .filter(|binding| binding.source == Some(target))
        {
            self.layout.remove(binding.surface, &self.recency);
        }
        self.layout.place(placement, *anchor, bindings, selected);
        let new_tabs = bindings
            .iter()
            .rev()
            .filter(|binding| binding.source != Some(target))
            .map(|binding| binding.surface);
        drop(self.recency.splice(..0, new_tabs));
        self.mark_recent(selected);
    }
}

records! {
    #[derive(Debug)]
    struct Presentation {
        bindings: Vec<BindingChange>, placement: DockPlacement, anchor: Option<SurfaceId>,
        role: Option<SurfaceRole>,
    }

    /// Bindings stay live while each participating window is reserved for a presentation.
    #[derive(Debug, Default)]
    pub struct Dockspace {
        started: bool, windows: HashMap<HostWindowId, WindowState>,
        /// A None value reserves a new logical surface until its first binding settles.
        bindings: HashMap<SurfaceId, Option<HostWindowId>>,
        presentations: HashMap<PresentationTicket, Presentation>,
        workspace_recency: Vec<SurfaceId>,
        utilities: HashSet<SurfaceId>,
        drag: Option<DragSession>,
    }
}

impl Dockspace {
    /// Bootstraps the already live primary surface and window at session startup.
    #[must_use]
    pub fn register(&mut self, surface: SurfaceId, window: HostWindowId) -> bool {
        if self.started {
            return false;
        }
        self.started = true;
        self.windows.insert(
            window,
            WindowState {
                phase: WindowPhase::Live,
                layout: WorkspaceLayout::Tabs {
                    surfaces: vec![surface],
                    active: Some(surface),
                },
                recency: vec![surface],
                ..WindowState::default()
            },
        );
        self.bindings.insert(surface, Some(window));
        self.workspace_recency.push(surface);
        true
    }

    /// Captures the committed panes of live windows, with the primary window first.
    ///
    /// Supply a unique, stable key for each persistent panel. Panels without a key and
    /// floating windows with no persistent panels are omitted.
    pub fn snapshot<'key>(
        &self,
        mut panel_key: impl FnMut(SurfaceId) -> Option<&'key str>,
        mut geometry: impl FnMut(HostWindowId) -> WindowGeometry,
    ) -> SavedWorkspaceLayout {
        let mut ids: Vec<_> = self.live_windows().collect();
        ids.sort_unstable_by_key(|&id| (id != HostWindowId::PRIMARY, id.0));
        let windows = ids
            .into_iter()
            .filter_map(|id| {
                let state = &self.windows[&id];
                let keys: HashMap<_, _> = state
                    .layout
                    .surfaces()
                    .filter_map(|surface| Some((surface, panel_key(surface)?)))
                    .collect();
                let layout = match state.layout.snapshot(&keys) {
                    Some(layout) => layout,
                    None if id == HostWindowId::PRIMARY => SavedPaneLayout::empty_tabs(),
                    None => return None,
                };
                let active = state
                    .recency
                    .iter()
                    .rev()
                    .find_map(|surface| keys.get(surface).copied())
                    .map(str::to_owned);
                Some(SavedWindowLayout {
                    layout,
                    active,
                    geometry: geometry(id),
                })
            })
            .collect();
        SavedWorkspaceLayout {
            schema_version: WORKSPACE_LAYOUT_SCHEMA_VERSION,
            windows,
        }
    }

    /// Bootstraps a fresh dockspace with panels recreated by the caller.
    ///
    /// Missing panels and repeated keys or surface IDs are skipped in pane order. Empty
    /// floating windows are dropped. A saved primary window can start with no tabs.
    /// Missing selections fall back to a surviving tab in the same pane, then to the first
    /// surviving pane in order.
    ///
    /// Returns the fresh window IDs and placement for the host to use at startup. Windowed
    /// geometry fits within the monitor nearest its saved origin, with ties favoring the primary.
    /// Windows without a saved position are centered on the primary or first available monitor.
    pub fn restore(
        &mut self,
        saved: &SavedWorkspaceLayout,
        mut panel_id: impl FnMut(&str) -> Option<SurfaceId>,
        monitors: &[MonitorBounds],
    ) -> Result<Vec<(HostWindowId, WindowGeometry)>, WorkspaceLayoutError> {
        if !matches!(saved.schema_version, 1 | WORKSPACE_LAYOUT_SCHEMA_VERSION) {
            return Err(WorkspaceLayoutError::UnsupportedVersion {
                found: saved.schema_version,
                supported: WORKSPACE_LAYOUT_SCHEMA_VERSION,
            });
        }
        if self.started {
            return Err(WorkspaceLayoutError::AlreadyStarted);
        }

        let mut restored = Self::default();
        let mut windows = Vec::new();
        let mut seen_keys = HashSet::new();
        for window in &saved.windows {
            let id = HostWindowId(HostWindowId::PRIMARY.0 + windows.len() as u64);
            let geometry = window.geometry.clamped(monitors).0;
            let container = DockRect::new([0.0; 2], geometry.size.map(|extent| extent as f32));
            let mut selected = None;
            let layout = window.layout.restore_window(
                container,
                window.active.as_deref(),
                &mut selected,
                &mut |key| {
                    if !seen_keys.insert(key) {
                        return None;
                    }
                    let surface = panel_id(key)?;
                    let Entry::Vacant(binding) = restored.bindings.entry(surface) else {
                        return None;
                    };
                    binding.insert(Some(id));
                    Some(surface)
                },
            );
            let layout = match layout {
                Some(layout) => layout,
                None if id == HostWindowId::PRIMARY => WorkspaceLayout::default(),
                None => continue,
            };
            let mut recency = Vec::new();
            layout.restore_recency(&mut recency);
            let mut state = WindowState {
                phase: WindowPhase::Live,
                layout,
                recency,
                ..WindowState::default()
            };
            if let Some(surface) = selected {
                state.mark_recent(surface);
            }
            restored.windows.insert(id, state);
            windows.push((id, geometry));
        }

        restored.workspace_recency = windows
            .iter()
            .rev()
            .flat_map(|(id, _)| restored.windows[id].recency.iter().copied())
            .collect();
        restored.started = !windows.is_empty();
        *self = restored;
        Ok(windows)
    }

    accessors! {
        pub fn window(&self, surface: SurfaceId) -> Option<HostWindowId> = self.bindings.get(&surface).copied().flatten();
        /// Returns the committed pane tree, including the empty tab group of an empty window.
        pub fn layout(&self, window: HostWindowId) -> Option<&WorkspaceLayout> =
            self.windows.get(&window).map(|state| &state.layout);
        pub fn surfaces(&self, window: HostWindowId) -> impl Iterator<Item = SurfaceId> + '_ =
            self.layout(window).into_iter().flat_map(WorkspaceLayout::surfaces);
        /// Visits the active surface first and remaining surfaces in fallback order.
        pub fn surfaces_by_recency(&self, window: HostWindowId) -> impl Iterator<Item = SurfaceId> + '_ =
            self.windows.get(&window).into_iter().flat_map(|state| state.recency.iter().rev().copied());
        pub fn active_surface(&self, window: HostWindowId) -> Option<SurfaceId> =
            self.surfaces_by_recency(window).next();
        pub fn is_admitted(&self, window: HostWindowId) -> bool =
            self.windows.get(&window).is_some_and(|state| state.phase == WindowPhase::Live);
        pub fn live_windows(&self) -> impl Iterator<Item = HostWindowId> + '_ =
            self.windows.keys().copied().filter(|&window| self.is_admitted(window));
        #[must_use]
        pub fn begin_presentation(&mut self, surface: SurfaceId, target: HostWindowId)
            -> Option<PresentationTicket> = self.begin_presentations(&[surface], target);
        #[must_use]
        pub fn begin_presentations(&mut self, surfaces: &[SurfaceId], target: HostWindowId)
            -> Option<PresentationTicket> = self.begin_presentations_at(surfaces, target, DockPlacement::Tab);
        #[must_use]
        pub fn begin_presentation_at(&mut self, surface: SurfaceId, target: HostWindowId,
            placement: DockPlacement,
        ) -> Option<PresentationTicket> = self.begin_presentations_at(&[surface], target, placement);
    }

    /// Records a successful in-window presentation without changing tab order or reservations.
    pub fn activate(&mut self, window: HostWindowId, surface: SurfaceId) -> bool {
        if self.window(surface) != Some(window) {
            return false;
        }
        let Some(state) = self.windows.get_mut(&window) else {
            return false;
        };
        let Some(WorkspaceLayout::Tabs { active, .. }) = state.layout.pane_mut(surface) else {
            return false;
        };
        *active = Some(surface);
        state.mark_recent(surface);
        self.mark_workspace_recent(surface);
        true
    }

    pub fn active_pane(&self, window: HostWindowId) -> Option<&WorkspaceLayout> {
        self.layout(window)?.pane(self.active_surface(window)?)
    }

    /// Classifies a committed surface. As with panel keys, role is application metadata.
    pub fn set_surface_role(&mut self, surface: SurfaceId, role: SurfaceRole) -> bool {
        if self.window(surface).is_none() {
            return false;
        }
        self.record_surface_role(surface, role);
        true
    }

    fn record_surface_role(&mut self, surface: SurfaceId, role: SurfaceRole) {
        match role {
            SurfaceRole::Document => self.utilities.remove(&surface),
            SurfaceRole::Utility => self.utilities.insert(surface),
        };
    }

    /// The workspace fallback for detached tools. Resolve the surface to host-owned context keys.
    pub fn active_document_context(&self) -> Option<ActiveDocumentPane> {
        self.workspace_recency.iter().rev().find_map(|&surface| {
            if self.utilities.contains(&surface) {
                return None;
            }
            Some(ActiveDocumentPane {
                window: self.window(surface)?,
                surface,
            })
        })
    }

    fn mark_workspace_recent(&mut self, surface: SurfaceId) {
        if self.workspace_recency.last() != Some(&surface) {
            self.workspace_recency
                .retain(|&previous| previous != surface);
            self.workspace_recency.push(surface);
        }
    }

    fn remove_binding(&mut self, surface: SurfaceId) {
        self.bindings.remove(&surface);
        self.workspace_recency
            .retain(|&previous| previous != surface);
        self.utilities.remove(&surface);
        if self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.surface() == surface)
        {
            self.cancel_drag();
        }
    }

    /// Resizes a committed split, clamping the first pane's fraction to `0.05..=0.95`.
    /// An empty path addresses the root. Reserved windows, invalid paths, and NaN are rejected.
    pub fn set_split_ratio(
        &mut self,
        window: HostWindowId,
        path: &[SplitBranch],
        ratio: f32,
    ) -> bool {
        let Some(state) = self.windows.get_mut(&window) else {
            return false;
        };
        if !state.accepts_presentation() || ratio.is_nan() {
            return false;
        }
        let mut layout = state.layout.docked_mut();
        for branch in path {
            let WorkspaceLayout::Split { first, second, .. } = layout else {
                return false;
            };
            layout = match branch {
                SplitBranch::First => first,
                SplitBranch::Second => second,
            };
        }
        let WorkspaceLayout::Split { ratio: stored, .. } = layout else {
            return false;
        };
        *stored = ratio.clamp(0.05, 0.95);
        true
    }

    /// Moves or resizes a contained pane using any surface in that pane as its anchor.
    /// Returns the committed bounds after clamping, or `None` for a reserved window or invalid rect.
    pub fn set_contained_bounds(
        &mut self,
        anchor: SurfaceId,
        bounds: DockRect,
        container: DockRect,
    ) -> Option<DockRect> {
        let bounds = bounds.clamped(container)?;
        let (panes, index) = self.editable_floating(anchor)?;
        panes[index].bounds = bounds;
        Some(bounds)
    }

    /// Raises a contained pane without altering tab selection or workspace document recency.
    pub fn raise_contained(&mut self, anchor: SurfaceId) -> bool {
        let Some((panes, index)) = self.editable_floating(anchor) else {
            return false;
        };
        if index + 1 < panes.len() {
            panes[index..].rotate_left(1);
        }
        true
    }

    /// Updates the viewport and fits committed floats, including during a pending presentation.
    /// Pending floats use the latest viewport when their frame is accepted.
    pub fn clamp_contained(&mut self, window: HostWindowId, container: DockRect) -> bool {
        let Some(state) = self
            .windows
            .get_mut(&window)
            .filter(|state| state.interactive())
        else {
            return false;
        };
        if container.clamped(container).is_none() {
            return false;
        }
        state.container = Some(container);
        if let WorkspaceLayout::ContainedFloating { floating, .. } = &mut state.layout {
            for pane in floating {
                pane.bounds = pane.bounds.clamped(container).unwrap_or(container);
            }
        }
        true
    }

    fn editable_floating(&mut self, anchor: SurfaceId) -> Option<(&mut Vec<FloatingPane>, usize)> {
        let window = self.window(anchor)?;
        self.windows
            .get_mut(&window)
            .filter(|state| state.accepts_presentation())?
            .layout
            .floating_mut(anchor)
    }

    /// Permanently removes a committed surface. Cancel any participant reservation first.
    pub fn detach_surface(&mut self, surface: SurfaceId) -> Option<HostWindowId> {
        let window = self.window(surface)?;
        let state = self.windows.get_mut(&window)?;
        if !state.accepts_presentation() {
            return None;
        }
        state.remove(surface);
        state.close = None;
        self.remove_binding(surface);
        Some(window)
    }

    records! {
        /// Reserves the roster together and invalidates participant close plans. A new window
        /// enters the live roster only after its first accepted `Presented` receipt.
        /// The first requested surface becomes active on success. Explicit placements allow
        /// in-window moves; their anchor must stay in the destination's committed roster.
        #[must_use]
        pub fn begin_presentations_at(
            &mut self, surfaces: &[SurfaceId], target: HostWindowId, placement: DockPlacement,
        ) -> Option<PresentationTicket> {
            self.reserve_presentations(surfaces, target, placement, None)
        }

        /// Presents a surface with a role that takes effect only when the frame is accepted.
        #[must_use]
        pub fn begin_presentation_with_role(
            &mut self, surface: SurfaceId, target: HostWindowId, placement: DockPlacement,
            role: SurfaceRole,
        ) -> Option<PresentationTicket> {
            self.reserve_presentations(&[surface], target, placement, Some(role))
        }

        fn reserve_presentations(
            &mut self, surfaces: &[SurfaceId], target: HostWindowId, placement: DockPlacement,
            role: Option<SurfaceRole>,
        ) -> Option<PresentationTicket> {
            if surfaces.is_empty()
                || self.windows
                    .get(&target).is_some_and(|window| !window.accepts_presentation())
            {
                return None;
            }

            let placement = match placement {
                DockPlacement::ContainedFloating { bounds, container } =>
                    DockPlacement::ContainedFloating { bounds: bounds.clamped(container)?, container },
                placement => placement,
            };
            let anchor = match placement {
                DockPlacement::Tab => self.active_surface(target),
                DockPlacement::Before(anchor) | DockPlacement::After(anchor) | DockPlacement::CenterTab { anchor }
                    => Some(anchor),
                DockPlacement::Split { anchor, ratio, .. }
                    if valid_split_ratio(ratio) => Some(anchor),
                DockPlacement::OuterEdge { ratio, .. } if valid_split_ratio(ratio) => None,
                DockPlacement::ContainedFloating { .. } => None,
                DockPlacement::Split { .. } | DockPlacement::OuterEdge { .. } => return None,
            };
            if anchor.is_some_and(|anchor| self.window(anchor) != Some(target) || surfaces.contains(&anchor)) {
                return None;
            }

            let mut seen = HashSet::with_capacity(surfaces.len());
            let mut bindings = Vec::with_capacity(surfaces.len());
            for &surface in surfaces {
                if !seen.insert(surface) {
                    return None;
                }
                let source = match self.bindings.get(&surface) {
                    None => None,
                    Some(None) => return None,
                    Some(&Some(source)) => {
                        if (source == target && placement == DockPlacement::Tab)
                            || !self.windows.get(&source)?.accepts_presentation() {
                            return None;
                        }
                        Some(source)
                    }
                };
                bindings.push(BindingChange { surface, source });
            }

            let ticket = PresentationTicket { target, generation: next_generation()?, };
            self.started = true;
            self.windows
                .entry(target).or_default().reserve_presentation(ticket);
            for binding in &bindings {
                if let Some(source) = binding.source {
                    if let Some(window) = self.windows.get_mut(&source) {
                        window.reserve_presentation(ticket);
                    }
                } else {
                    self.bindings.insert(binding.surface, None);
                }
            }
            self.presentations.insert(ticket, Presentation { bindings, placement, anchor, role });
            if self.drag.as_ref().is_some_and(|drag| surfaces.contains(&drag.surface())) {
                self.cancel_drag();
            }
            Some(ticket)
        }
    }

    /// Instructions the host can inspect while preparing the destination. Apply ownership changes
    /// only after the exact presentation succeeds. A new surface needs no handoff.
    pub fn pending_handoffs(
        &self,
        ticket: PresentationTicket,
    ) -> impl Iterator<Item = SurfaceMoveReceipt> + '_ {
        self.presentations
            .get(&ticket)
            .into_iter()
            .flat_map(move |presentation| {
                presentation.bindings.iter().filter_map(move |binding| {
                    let source = binding.source?;
                    Some(SurfaceMoveReceipt {
                        surface: binding.surface,
                        source,
                        target: ticket.target,
                        policy: if source == ticket.target {
                            HandoffPolicy::KeepComposition
                        } else {
                            HandoffPolicy::TransferComposition
                        },
                    })
                })
            })
    }

    /// Settles a frame and returns the committed handoffs. Dropped frames produce no handoffs.
    pub fn acknowledge_with_handoffs(
        &mut self,
        ticket: PresentationTicket,
        receipt: PresentationReceipt,
    ) -> Option<(PresentationOutcome, Vec<SurfaceMoveReceipt>)> {
        let handoffs = if receipt == PresentationReceipt::Presented(ticket.target) {
            self.pending_handoffs(ticket).collect()
        } else {
            Vec::new()
        };
        Some((self.acknowledge(ticket, receipt)?, handoffs))
    }

    records! {
        /// Settles a frame once, committing bindings, tab order and layout together.
        pub fn acknowledge(
            &mut self, ticket: PresentationTicket, receipt: PresentationReceipt,
        ) -> Option<PresentationOutcome> {
            let presented = match receipt {
                PresentationReceipt::Presented(window) if window == ticket.target => true,
                PresentationReceipt::Dropped(window) if window == ticket.target => false,
                _ => return None,
            };
            let mut presentation = self.presentations.remove(&ticket)?;
            let target = self.windows.get_mut(&ticket.target)?;
            target.presentation = None;
            let first_live = presented && target.phase == WindowPhase::Staged;
            if presented {
                target.phase = WindowPhase::Live;
                target.commit_placement(ticket.target, &presentation);
                for binding in &presentation.bindings {
                    self.bindings.insert(binding.surface, Some(ticket.target));
                }
                if let Some(role) = presentation.role {
                    self.record_surface_role(presentation.bindings[0].surface, role);
                }
                drop(self.workspace_recency.splice(..0, presentation.bindings.iter().rev()
                    .filter(|binding| binding.source.is_none()).map(|binding| binding.surface)));
                self.mark_workspace_recent(presentation.bindings[0].surface);
            }

            presentation.bindings.retain(|binding| binding.source != Some(ticket.target));
            for binding in &presentation.bindings {
                if let Some(source) = binding.source {
                    if let Some(window) = self.windows.get_mut(&source) {
                        window.presentation = None;
                        if presented {
                            window.remove(binding.surface);
                        }
                    }
                } else if !presented {
                    self.bindings.remove(&binding.surface);
                }
            }

            Some(if presented {
                PresentationOutcome::Presented { first_live, bindings: presentation.bindings }
            } else {
                PresentationOutcome::Dropped
            })
        }
    }

    /// Drops the reservation involving `participant`, whether it is a source or the target.
    /// The returned ticket identifies the native window whose pending frame must be cleared.
    #[must_use]
    pub fn cancel_presentation(&mut self, participant: HostWindowId) -> Option<PresentationTicket> {
        let ticket = self.windows.get(&participant)?.presentation?;
        self.acknowledge(ticket, PresentationReceipt::Dropped(ticket.target))?;
        Some(ticket)
    }

    pub fn transferring_from(&self, window: HostWindowId, surface: SurfaceId) -> bool {
        self.windows
            .get(&window)
            .and_then(|state| state.presentation)
            .filter(|ticket| ticket.target != window)
            .and_then(|ticket| self.presentations.get(&ticket))
            .is_some_and(|presentation| {
                presentation
                    .bindings
                    .iter()
                    .any(|binding| binding.surface == surface && binding.source == Some(window))
            })
    }

    accessors! {
        /// Resolves a visible destination after the host proves clearance for the current event.
        pub fn destination(&self, surface: SurfaceId, clearance: PointerClearance) -> Option<HostWindowId> =
            self.destination_window(self.window(surface)?, clearance);
        /// Resolves the native hit directly, even if an admitted window has no tabs.
        pub fn destination_window(&self, window: HostWindowId, clearance: PointerClearance) -> Option<HostWindowId> = {
            (clearance == PointerClearance::Unobstructed && self.is_admitted(window)
                && self.pointer_passthrough(window) == Some(PointerPassthrough::Disabled)).then_some(window)
        };
        /// Allows routing through a dragged window after native passthrough is confirmed.
        pub fn destination_through(&self, dragged_window: HostWindowId, surface: SurfaceId,
            clearance: PointerClearance) -> Option<HostWindowId> =
            self.destination_window_through(dragged_window, self.window(surface)?, clearance);
        /// Like [`Self::destination_through`], without a required tab at the destination.
        pub fn destination_window_through(&self, dragged_window: HostWindowId, window: HostWindowId,
            clearance: PointerClearance) -> Option<HostWindowId> = {
            let dragged = self.windows.get(&dragged_window)?;
            (dragged.interactive() && dragged.passthrough == PointerPassthrough::Enabled)
                .then(|| self.destination_window(window, clearance))?
        };
    }

    records! {
        /// Captures an unreserved window's roster for one deferred approval.
        #[must_use]
        pub fn request_close(&mut self, window: HostWindowId) -> Option<ClosePlan> {
            let state = self.windows.get_mut(&window)?;
            if state.phase != WindowPhase::Live || state.presentation.is_some() || state.close.is_some() {
                return None;
            }
            let generation = next_generation()?;
            state.close = Some(generation);
            Some(ClosePlan { window, generation, surfaces: state.layout.surfaces().collect(), })
        }
    }

    /// Settles a current plan. Rejection preserves bindings, routing and window lifetime.
    #[must_use]
    pub fn resolve_close(
        &mut self,
        plan: &ClosePlan,
        decision: CloseDecision,
    ) -> Option<CloseOutcome> {
        let state = self.windows.get_mut(&plan.window)?;
        if state.close != Some(plan.generation) {
            return None;
        }
        match decision {
            CloseDecision::Allow => self.quiesce(plan.window).map(CloseOutcome::Approved),
            CloseDecision::Cancel => {
                state.close = None;
                Some(CloseOutcome::Rejected)
            }
            CloseDecision::Defer => None,
        }
    }

    accessors! {
        /// Ends the logical window lifetime after its presentations settle, detaching all surfaces.
        /// Call [`Self::begin_retirement`] once any pending pointer effect has settled.
        pub fn quiesce(&mut self, window: HostWindowId) -> Option<Vec<SurfaceId>> = {
            let state = self.windows.get_mut(&window)?;
            if state.presentation.is_some() || matches!(state.phase, WindowPhase::Retiring(_)) { return None; }
            state.phase = WindowPhase::Closing;
            state.close = None;
            let surfaces: Vec<_> = std::mem::take(&mut state.layout).surfaces().collect();
            state.recency.clear();
            for surface in &surfaces { self.remove_binding(*surface); }
            Some(surfaces)
        };
    }

    records! {
        #[must_use]
        pub fn set_pointer_passthrough(
            &mut self, window: HostWindowId, enabled: bool,
        ) -> Option<SetPointerPassthrough> {
            let state = self.windows.get_mut(&window)?;
            if !(state.interactive() || !enabled && state.phase == WindowPhase::Closing)
                || matches!(state.passthrough, PointerPassthrough::Pending(_))
                || state.passthrough == settled_passthrough(enabled)
            {
                return None;
            }
            let effect = SetPointerPassthrough { window, generation: next_generation()?, enabled, };
            state.passthrough = PointerPassthrough::Pending(effect);
            Some(effect)
        }
    }

    /// Settles the exact native operation. Failure revokes proof of both hit-test states.
    pub fn acknowledge_pointer_passthrough(
        &mut self,
        effect: SetPointerPassthrough,
        ack: PointerPassthroughAck,
    ) -> bool {
        let Some(state) = self.windows.get_mut(&effect.window) else {
            return false;
        };
        if state.passthrough != PointerPassthrough::Pending(effect) {
            return false;
        }
        state.passthrough = match ack {
            PointerPassthroughAck::Applied => settled_passthrough(effect.enabled),
            PointerPassthroughAck::Failed => PointerPassthrough::Unknown,
        };
        true
    }

    pub fn pointer_passthrough(&self, window: HostWindowId) -> Option<PointerPassthrough> {
        Some(self.windows.get(&window)?.passthrough)
    }

    /// Freezes an empty window with no pending protocol work before draining GPU submissions.
    #[must_use]
    pub fn begin_retirement(&mut self, window: HostWindowId) -> Option<RetirementTicket> {
        let state = self.windows.get_mut(&window)?;
        if !state.layout.is_empty()
            || window == HostWindowId::PRIMARY && state.phase == WindowPhase::Live
            || state.presentation.is_some()
            || state.close.is_some()
            || matches!(state.phase, WindowPhase::Retiring(_))
            || matches!(state.passthrough, PointerPassthrough::Pending(_))
        {
            return None;
        }
        let ticket = RetirementTicket {
            window,
            generation: next_generation()?,
        };
        state.phase = WindowPhase::Retiring(ticket);
        Some(ticket)
    }

    pub fn retirement_tickets(&self) -> impl Iterator<Item = RetirementTicket> + '_ {
        self.windows.values().filter_map(|state| match state.phase {
            WindowPhase::Retiring(ticket) => Some(ticket),
            _ => None,
        })
    }

    /// After GPU quiescence, authorizes dropping the corresponding native window.
    #[must_use]
    pub fn acknowledge_retirement(&mut self, ticket: RetirementTicket) -> bool {
        if self
            .windows
            .get(&ticket.window)
            .is_none_or(|state| state.phase != WindowPhase::Retiring(ticket))
        {
            return false;
        }
        self.windows.remove(&ticket.window);
        true
    }
}

fn valid_split_ratio(ratio: f32) -> bool {
    ratio > 0.0 && ratio < 1.0 && 1.0 - ratio < 1.0
}

fn settled_passthrough(enabled: bool) -> PointerPassthrough {
    if enabled {
        PointerPassthrough::Enabled
    } else {
        PointerPassthrough::Disabled
    }
}

fn next_generation() -> Option<u64> {
    // Exact receipts also reject tickets issued by another Dockspace in the same process.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut previous = NEXT.load(Ordering::Relaxed);
    while let Err(found) = NEXT.compare_exchange_weak(
        previous,
        previous.checked_add(1)?,
        Ordering::Relaxed,
        Ordering::Relaxed,
    ) {
        previous = found;
    }
    Some(previous)
}
