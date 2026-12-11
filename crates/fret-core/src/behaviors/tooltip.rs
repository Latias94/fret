//! Clock-driven tooltip behavior for native and embedded surfaces.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{
    FocusCause, Interaction, Layer, LayerKind, MountTimer, Placement, PlacementTarget, finite,
};
use crate::{NodeId, PointerId, SeatId, SeatStamp, TreeError, UiTree, layout::Display};

const WARM_GRACE_NS: u64 = 400_000_000;

fn seconds_to_ns(seconds: f32) -> u64 {
    (f64::from(finite(seconds).max(0.0)) * 1e9).ceil() as u64
}

/// A retained content subtree and its hover timing in seconds and logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tooltip {
    /// Retained root presented when the tooltip is shown.
    pub content: NodeId,
    /// Hover time in seconds before a cold tooltip appears.
    pub dwell_seconds: f32,
    /// Pointer travel in logical pixels allowed during the hover dwell.
    pub jitter: f32,
    /// Positioning relative to the tooltip anchor.
    pub placement: Placement,
    /// Lets pointer input reach the tooltip and preserves hover during travel from the anchor.
    pub interactive: bool,
}

impl Tooltip {
    /// Creates a passive tooltip with a 0.45-second dwell and five logical pixels of hover tolerance.
    pub fn new(content: NodeId) -> Self {
        Self {
            content,
            dwell_seconds: 0.45,
            jitter: 5.0,
            interactive: false,
            placement: Placement {
                gap: 8.0,
                margin: 4.0,
                ..Placement::default()
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Provider {
    spec: Tooltip,
    display: Display,
    owned: bool,
}

impl Provider {
    fn layer(self, anchor: NodeId) -> Layer {
        let spec = self.spec;
        Layer::new(spec.content, LayerKind::Tooltip).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement_target = Some(PlacementTarget::Anchor(anchor));
            layer.placement = Some(spec.placement);
            layer.occlude = spec.interactive;
            layer.safe_corridor = spec.interactive;
            layer.hide_when_detached = true;
            layer.hide_on_close = true;
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Hover {
    anchor: NodeId,
    pointer: PointerId,
    seat: SeatStamp,
    origin: [f32; 2],
}

impl Hover {
    fn same_trigger(self, other: Self) -> bool {
        (self.anchor, self.pointer, self.seat) == (other.anchor, other.pointer, other.seat)
    }

    fn within_jitter(self, next: Self, jitter: f32) -> bool {
        self.same_trigger(next)
            && (self.origin[0] - next.origin[0]).hypot(self.origin[1] - next.origin[1]) <= jitter
    }
}

#[derive(Debug)]
struct Pending {
    hover: Hover,
    deadline_ns: u64,
    _timer: Option<MountTimer>,
}

#[derive(Debug, Clone, Copy)]
struct Shown {
    anchor: NodeId,
    content: NodeId,
    seat: SeatStamp,
    trigger: Trigger,
}

#[derive(Debug, Clone, Copy)]
enum Trigger {
    Hover { sample: Hover, warm: bool },
    Focus,
    Semantic,
}

#[derive(Debug, Default)]
struct SurfaceTooltips {
    pending: Option<Pending>,
    shown: Option<Shown>,
    suppressed_hover: Option<Hover>,
    suppressed_focus: SmallVec<[NodeId; 2]>,
    elapsed_ns: u64,
    warm_until: Option<u64>,
    warm_mount: Option<NodeId>,
}

impl SurfaceTooltips {
    fn is_empty(&self) -> bool {
        self.pending.is_none()
            && self.shown.is_none()
            && self.suppressed_hover.is_none()
            && self.suppressed_focus.is_empty()
            && self.warm_until.is_none()
    }

    fn tracked_focus(&self) -> Option<NodeId> {
        let shown = self.shown?;
        matches!(shown.trigger, Trigger::Focus).then_some(shown.anchor)
    }
}

#[derive(Debug, Default)]
pub(crate) struct TooltipState {
    providers: FxHashMap<NodeId, Provider>,
    anchors: FxHashMap<NodeId, NodeId>,
    surfaces: FxHashMap<NodeId, SurfaceTooltips>,
    rescan: bool,
}

impl TooltipState {
    fn store(&mut self, root: NodeId, surface: SurfaceTooltips) {
        if !surface.is_empty() {
            self.surfaces.insert(root, surface);
        }
    }

    pub(crate) fn rebase_clock(&mut self, now: u64) {
        for surface in self.surfaces.values_mut() {
            let rebase =
                |deadline: u64| now.saturating_add(deadline.saturating_sub(surface.elapsed_ns));
            if let Some(pending) = &mut surface.pending {
                pending.deadline_ns = rebase(pending.deadline_ns);
            }
            surface.warm_until = surface
                .warm_until
                .filter(|&deadline| deadline > surface.elapsed_ns)
                .map(rebase);
        }
    }
}

impl UiTree {
    /// Registers retained tooltip content for a trigger. The manager controls its display.
    /// Triggers on the same surface share a warm window for hover transfers.
    pub fn set_tooltip(&mut self, anchor: NodeId, spec: Option<Tooltip>) -> Result<(), TreeError> {
        let provider = if let Some(spec) = spec {
            self.kind(anchor).ok_or(TreeError::MissingNode)?;
            let display = self
                .styles
                .flags
                .get(spec.content)
                .ok_or(TreeError::MissingNode)?
                .display();
            if self.is_within(anchor, spec.content)
                || self
                    .tooltips
                    .anchors
                    .get(&spec.content)
                    .is_some_and(|&owner| owner != anchor)
            {
                return Err(TreeError::InvalidLayer);
            }
            let display = if display == Display::None {
                Display::Flex
            } else {
                display
            };
            Some(Provider {
                spec,
                display,
                owned: false,
            })
        } else {
            None
        };
        if self.tooltips.providers.get(&anchor).map(|p| p.spec) == spec {
            return Ok(());
        }
        self.remove_tooltip_provider(anchor);
        if let Some(provider) = provider {
            self.style_mut(provider.spec.content, |style| style.display = Display::None)?;
            self.tooltips.anchors.insert(provider.spec.content, anchor);
            self.tooltips.providers.insert(anchor, provider);
            self.tooltips.rescan = true;
            self.mark_semantics(anchor);
        }
        Ok(())
    }

    /// Registers a plain-text tooltip with native default styling.
    pub fn set_tooltip_text(
        &mut self,
        anchor: NodeId,
        text: Option<&str>,
    ) -> Result<(), TreeError> {
        let owned = self
            .tooltips
            .providers
            .get(&anchor)
            .filter(|provider| provider.owned);
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            return if owned.is_some() {
                self.set_tooltip(anchor, None)
            } else {
                Ok(())
            };
        };
        if let Some(provider) = owned {
            return self.set_text(provider.spec.content, text);
        }
        self.kind(anchor).ok_or(TreeError::MissingNode)?;
        let style = crate::NodeStyle::default().with(|style| {
            use crate::layout::{EdgeInsets, Length};
            style.padding = EdgeInsets::all(Length::Px(6.0));
            style.background = fret_render::Color::from_srgb8(32, 32, 36, 255);
            style.text_color = fret_render::Color::WHITE;
        });
        let content = self.spawn(crate::NodeKind::Text(text.into()), style);
        if let Err(error) = self.set_tooltip(anchor, Some(Tooltip::new(content))) {
            let _ = self.remove_subtree(content);
            return Err(error);
        }
        if let Some(provider) = self.tooltips.providers.get_mut(&anchor) {
            provider.owned = true;
        }
        Ok(())
    }

    pub(crate) fn remove_tooltip(&mut self, node: NodeId) {
        self.retire_tooltip_surface(node);
        self.remove_tooltip_provider(node);
    }

    fn remove_tooltip_provider(&mut self, node: NodeId) {
        let anchor = self.tooltips.anchors.get(&node).copied().unwrap_or(node);
        if let Some(provider) = self.tooltips.providers.remove(&anchor) {
            self.tooltips.anchors.remove(&provider.spec.content);
            if let Some(root) = self.layers.surface(provider.spec.content)
                && let Some(shown) = self.tooltips.surfaces.get(&root).and_then(|s| s.shown)
                && shown.anchor == anchor
            {
                self.close_tooltip(root, shown);
            }
            if provider.owned && node != provider.spec.content {
                let _ = self.remove_subtree(provider.spec.content);
            }
            if self.tooltips.providers.is_empty() {
                self.tooltips.surfaces.clear();
                self.tooltips.rescan = false;
                self.mark_semantics(anchor);
                return;
            }
            self.tooltips.surfaces.retain(|_, surface| {
                if surface
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.hover.anchor == anchor)
                {
                    surface.pending = None;
                }
                surface.shown = surface.shown.filter(|shown| shown.anchor != anchor);
                surface.suppressed_hover = surface
                    .suppressed_hover
                    .filter(|hover| hover.anchor != anchor);
                surface.suppressed_focus.retain(|id| *id != anchor);
                !surface.is_empty()
            });
            self.mark_semantics(anchor);
        }
    }

    pub(crate) fn has_tooltip(&self, anchor: NodeId) -> bool {
        self.tooltips.providers.contains_key(&anchor)
    }

    pub(crate) fn tooltip_hover_changed(&mut self) {
        self.tooltips.rescan |= !self.tooltips.providers.is_empty();
    }

    pub(crate) fn has_tooltip_work(&self) -> bool {
        if self.tooltips.providers.is_empty() {
            return false;
        }
        self.tooltips
            .surfaces
            .keys()
            .copied()
            .chain(self.pointer_surfaces())
            .chain(self.tooltip_focus_roots())
            .any(|root| self.tooltip_wake(root, self.frame_monotonic_ns()).is_some())
    }

    pub(crate) fn tooltip_wake(&self, root: NodeId, now: u64) -> Option<(Option<NodeId>, u64)> {
        if self.tooltips.providers.is_empty() {
            return None;
        }
        let surface = self.tooltips.surfaces.get(&root);
        let deadline_in_host_clock = |surface: &SurfaceTooltips, deadline: u64| {
            if self.frame_monotonic_ns.is_some() {
                deadline
            } else {
                now.saturating_add(deadline.saturating_sub(surface.elapsed_ns))
            }
        };
        let shown = surface.and_then(|surface| surface.shown);
        if !shown.is_some_and(|shown| {
            matches!(shown.trigger, Trigger::Semantic) || self.tooltip_contains_focus(root, shown)
        }) && let Some(anchor) = self
            .tooltip_focus_candidates(root)
            .map(|(anchor, _)| anchor)
            .find(|anchor| surface.is_none_or(|surface| !surface.suppressed_focus.contains(anchor)))
            && surface.and_then(SurfaceTooltips::tracked_focus) != Some(anchor)
            && (shown.is_some_and(|shown| shown.anchor == anchor)
                || self.can_open_focus_tooltip(anchor, shown))
        {
            return Some((Some(anchor), now));
        }
        if let Some(surface) = surface
            && let Some(pending) = &surface.pending
            && let Some((candidate, provider)) = self.tooltip_candidate(root)
            && pending
                .hover
                .within_jitter(candidate, finite(provider.spec.jitter).max(0.0))
        {
            return Some((
                Some(pending.hover.anchor),
                deadline_in_host_clock(surface, pending.deadline_ns),
            ));
        }
        let hover_update = self.tooltips.rescan
            && (self.pointer_surfaces().any(|surface| surface == root)
                || surface.is_some_and(|surface| surface.suppressed_hover.is_some())
                || shown.is_some_and(|shown| !matches!(shown.trigger, Trigger::Focus)));
        let pending_cleanup = surface.is_some_and(|surface| {
            surface.pending.is_some()
                || surface.suppressed_focus.iter().any(|anchor| {
                    !self
                        .tooltip_focus_candidates(root)
                        .any(|(id, _)| id == *anchor)
                })
                || surface.tracked_focus().is_some_and(|anchor| {
                    !self
                        .tooltip_focus_candidates(root)
                        .any(|(id, _)| id == anchor)
                        && !shown.is_some_and(|shown| self.tooltip_contains_focus(root, shown))
                })
        });
        if hover_update || pending_cleanup {
            return Some((shown.map(|shown| shown.anchor), now));
        }
        let surface = surface?;
        Some((None, deadline_in_host_clock(surface, surface.warm_until?)))
    }

    pub(crate) fn tick_all_tooltips(&mut self, dt: f32) -> bool {
        if !self.has_tooltip_work() {
            return false;
        }
        let mut roots: SmallVec<[_; 4]> = self.tooltips.surfaces.keys().copied().collect();
        for root in self.pointer_surfaces().chain(self.tooltip_focus_roots()) {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        let mut changed = false;
        for root in roots {
            changed |= self.tick_tooltips(root, dt);
        }
        self.tooltips.rescan = false;
        changed
    }

    fn tooltip_candidate(&self, root: NodeId) -> Option<(Hover, Provider)> {
        if !self.window_has_focus(root) {
            return None;
        }
        let (device, pointer, anchor, origin) = self.hovered_trigger(root, |id| {
            self.tooltips.providers.contains_key(&id)
                && self.can_interact_in(root, id, Interaction::Pointer)
        })?;
        Some((
            Hover {
                anchor,
                pointer,
                seat: self.seat_stamp(self.pointer_device_seat(device)),
                origin,
            },
            self.tooltips.providers[&anchor],
        ))
    }

    fn tooltip_focus_candidates(
        &self,
        root: NodeId,
    ) -> impl Iterator<Item = (NodeId, SeatId)> + '_ {
        let active = self.window_has_focus(root);
        self.focused_seats().filter_map(move |(seat, focus)| {
            if !active
                || self.focus_surface(seat) != Some(root)
                || !self.focus_visible_for_seat(seat)
                || self.focus_cause_for_seat(seat) == Some(FocusCause::Restored)
            {
                return None;
            }
            let anchor = self.tooltip_anchor_for_focus(focus)?;
            (self.can_interact_for_seat(root, seat, focus, Interaction::Focus)
                && self.visible_anchor_bounds(root, focus).is_some()
                && (anchor == focus || self.visible_anchor_bounds(root, anchor).is_some()))
            .then_some((anchor, seat))
        })
    }

    fn tooltip_contains_focus(&self, root: NodeId, shown: Shown) -> bool {
        self.window_has_focus(root)
            && self.tooltips.providers[&shown.anchor].spec.interactive
            && self.focused_seats().any(|(seat, focus)| {
                self.focus_surface(seat) == Some(root) && self.is_within(focus, shown.content)
            })
    }

    fn tooltip_anchor_for_focus(&self, focus: NodeId) -> Option<NodeId> {
        self.ancestors(focus).find(|&id| self.has_tooltip(id))
    }

    fn tooltip_focus_roots(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.focused_seats()
            .filter(|&(seat, _)| self.focus_visible_for_seat(seat))
            .filter_map(|(seat, _)| self.focus_surface(seat))
    }

    pub(crate) fn retire_tooltip_surface(&mut self, root: NodeId) -> bool {
        self.tooltips
            .surfaces
            .remove(&root)
            .and_then(|surface| surface.shown)
            .is_some_and(|shown| self.close_tooltip(root, shown))
    }

    pub(crate) fn tooltip_layer_closed(&mut self, root: NodeId, content: NodeId) {
        if let Some(surface) = self.tooltips.surfaces.get_mut(&root)
            && surface.shown.is_some_and(|shown| shown.content == content)
        {
            surface.shown = None;
            if surface.is_empty() {
                self.tooltips.surfaces.remove(&root);
            }
        }
    }

    fn close_tooltip(&mut self, root: NodeId, shown: Shown) -> bool {
        self.tooltip_is_open(root, shown) && self.retire_layer(shown.content)
    }

    fn tooltip_is_open(&self, root: NodeId, shown: Shown) -> bool {
        self.layers().surface(shown.content) == Some(root)
            && self.layers().layer(shown.content).is_some_and(|layer| {
                layer.kind == LayerKind::Tooltip && layer.anchor == Some(shown.anchor)
            })
    }

    fn can_open_focus_tooltip(&self, anchor: NodeId, shown: Option<Shown>) -> bool {
        let provider = self.tooltips.providers[&anchor];
        !self.layers().contains(provider.spec.content)
            && self
                .can_admit_mount_overlay(provider.layer(anchor), shown.map(|shown| shown.content))
    }

    fn open_tooltip(
        &mut self,
        root: NodeId,
        anchor: NodeId,
        provider: Provider,
        trigger: Trigger,
        seat: SeatId,
    ) -> Option<Shown> {
        let spec = provider.spec;
        let display = self.styles.flags.get(spec.content)?.display();
        if self.layers().contains(spec.content)
            || self.visible_anchor_bounds(root, anchor).is_none()
        {
            return None;
        }
        let _ = self.style_mut(spec.content, |style| style.display = provider.display);
        if self
            .open_layer_for_seat(root, provider.layer(anchor), seat)
            .is_err()
        {
            let _ = self.style_mut(spec.content, |style| style.display = display);
            return None;
        }
        let channel = self.intern_state_attr_channel("core-tooltip");
        self.set_state_attr(
            spec.content,
            channel,
            "data-instant",
            matches!(trigger, Trigger::Hover { warm: true, .. }).then_some("group"),
        );
        Some(Shown {
            anchor,
            content: spec.content,
            seat: self.seat_stamp(seat),
            trigger,
        })
    }

    pub(crate) fn show_semantic_tooltip(&mut self, root: NodeId, anchor: NodeId) -> bool {
        let Some(&provider) = self.tooltips.providers.get(&anchor) else {
            return false;
        };
        let previous = self
            .tooltips
            .surfaces
            .remove(&root)
            .and_then(|surface| surface.shown);
        let shown = if let Some(shown) = previous.filter(|shown| {
            shown.anchor == anchor
                && shown.seat == self.seat_stamp(SeatId::PRIMARY)
                && self.tooltip_is_open(root, *shown)
        }) {
            Some(Shown {
                trigger: Trigger::Semantic,
                ..shown
            })
        } else {
            if let Some(shown) = previous {
                self.close_tooltip(root, shown);
            }
            self.open_tooltip(root, anchor, provider, Trigger::Semantic, SeatId::PRIMARY)
        };
        self.tooltips.store(
            root,
            SurfaceTooltips {
                shown,
                ..SurfaceTooltips::default()
            },
        );
        shown.is_some()
    }

    pub(crate) fn hide_semantic_tooltip(&mut self, root: NodeId, anchor: NodeId) -> bool {
        let Some(shown) = self
            .tooltips
            .surfaces
            .get(&root)
            .and_then(|surface| surface.shown)
            .filter(|shown| shown.anchor == anchor)
        else {
            return false;
        };
        let suppressed_hover = self
            .tooltip_candidate(root)
            .map(|(hover, _)| hover)
            .filter(|hover| hover.anchor == anchor);
        let suppressed_focus = self
            .tooltip_focus_candidates(root)
            .map(|(anchor, _)| anchor)
            .filter(|&id| id == anchor)
            .collect();
        self.tooltips.surfaces.remove(&root);
        let closed = self.close_tooltip(root, shown);
        self.tooltips.store(
            root,
            SurfaceTooltips {
                suppressed_hover,
                suppressed_focus,
                ..SurfaceTooltips::default()
            },
        );
        closed
    }

    pub(crate) fn dismiss_visible_tooltip(
        &mut self,
        root: NodeId,
        target: Option<NodeId>,
        seat: SeatId,
    ) -> bool {
        let opened = self
            .tooltips
            .surfaces
            .get(&root)
            .and_then(|surface| surface.shown)
            .is_some_and(|shown| {
                shown.seat == self.seat_stamp(seat)
                    && self.tooltip_is_open(root, shown)
                    && self.mount_scope(shown.anchor).is_none_or(|owner| {
                        target.and_then(|node| self.mount_scope(node)) == Some(owner)
                    })
            });
        if opened {
            self.cancel_tooltip(root);
        }
        opened
    }

    pub(crate) fn cancel_tooltip(&mut self, root: NodeId) {
        self.cancel_tooltip_except_focus(root, None);
    }

    pub(crate) fn suppress_restored_tooltips(&mut self, root: NodeId) {
        if self.tooltips.providers.is_empty() {
            return;
        }
        let mut roots = SmallVec::<[NodeId; 4]>::new();
        roots.push(root);
        for child in self.tooltip_focus_roots() {
            if !roots.contains(&child) && self.surface_ancestors(child).any(|id| id == root) {
                roots.push(child);
            }
        }
        for root in roots {
            self.cancel_tooltip(root);
        }
    }

    /// Dismisses a tooltip whose trigger is being activated without a pointer press.
    pub fn dismiss_tooltip_on_activation(&mut self, root: NodeId, target: NodeId) {
        if let Some(shown) = self
            .tooltips
            .surfaces
            .get(&root)
            .and_then(|surface| surface.shown)
            && self.is_within(target, shown.anchor)
        {
            self.hide_semantic_tooltip(root, shown.anchor);
        }
    }

    pub(crate) fn interactive_tooltip_contains_press(
        &self,
        root: NodeId,
        pointer: PointerId,
        target: Option<NodeId>,
    ) -> bool {
        self.tooltips
            .surfaces
            .get(&root)
            .and_then(|surface| surface.shown)
            .is_some_and(|shown| {
                self.tooltips.providers[&shown.anchor].spec.interactive
                    && self.tooltip_is_open(root, shown)
                    && (target.is_some_and(|target| self.is_within(target, shown.content))
                        || self.pointer_hits_layer(root, pointer, shown.content))
            })
    }

    pub(crate) fn cancel_tooltip_for_target(
        &mut self,
        root: NodeId,
        target: Option<NodeId>,
        new_focus: Option<NodeId>,
        seat: SeatId,
    ) {
        if let Some(surface) = self.tooltips.surfaces.get(&root)
            && let Some((anchor, presenter)) = surface
                .shown
                .map(|shown| (shown.anchor, shown.seat))
                .or_else(|| {
                    surface
                        .pending
                        .as_ref()
                        .map(|pending| (pending.hover.anchor, pending.hover.seat))
                })
            && (presenter != self.seat_stamp(seat)
                || self.mount_scope(anchor).is_some_and(|owner| {
                    target.and_then(|node| self.mount_scope(node)) != Some(owner)
                }))
        {
            return;
        }
        self.cancel_tooltip_except_focus(root, new_focus);
    }

    /// Dismisses the old tooltip while allowing a new keyboard focus target to show its own.
    pub(crate) fn cancel_tooltip_except_focus(&mut self, root: NodeId, new_focus: Option<NodeId>) {
        if self.tooltips.providers.is_empty() {
            return;
        }
        let surface = self.tooltips.surfaces.remove(&root).unwrap_or_default();
        let suppressed_hover = self
            .tooltip_candidate(root)
            .map(|(hover, _)| hover)
            .or_else(|| surface.pending.as_ref().map(|pending| pending.hover))
            .or_else(|| match surface.shown?.trigger {
                Trigger::Hover { sample, .. } => Some(sample),
                _ => None,
            })
            .or(surface.suppressed_hover);
        let new_anchor = new_focus.and_then(|id| self.tooltip_anchor_for_focus(id));
        let suppressed_focus = self
            .tooltip_focus_candidates(root)
            .map(|(anchor, _)| anchor)
            .filter(|&anchor| Some(anchor) != new_anchor)
            .collect();
        if let Some(shown) = surface.shown {
            self.close_tooltip(root, shown);
        }
        self.tooltips.store(
            root,
            SurfaceTooltips {
                suppressed_hover,
                suppressed_focus,
                ..SurfaceTooltips::default()
            },
        );
    }

    /// Settles hover dwell and warm transfer on the latest frame time sample.
    /// Without a sampled frame clock, `dt` advances this surface's elapsed time.
    #[must_use]
    pub fn tick_tooltips(&mut self, root: NodeId, dt: f32) -> bool {
        if self.tooltips.providers.is_empty() {
            return false;
        }
        let mut surface = self.tooltips.surfaces.remove(&root).unwrap_or_default();
        let before = surface.elapsed_ns;
        surface.elapsed_ns = before.saturating_add(seconds_to_ns(dt));
        let now = self.frame_monotonic_ns.unwrap_or(surface.elapsed_ns);
        let dwell_start = self.frame_monotonic_ns.unwrap_or(before);
        let changed = self.tick_surface_tooltip(root, now, dwell_start, &mut surface);
        self.tooltips.store(root, surface);
        changed
    }

    fn tick_surface_tooltip(
        &mut self,
        root: NodeId,
        now: u64,
        dwell_start: u64,
        surface: &mut SurfaceTooltips,
    ) -> bool {
        surface.warm_until = surface.warm_until.filter(|&deadline| now < deadline);
        surface.shown = surface
            .shown
            .filter(|&shown| self.tooltip_is_open(root, shown));
        if let Some(shown) = surface.shown
            && matches!(shown.trigger, Trigger::Semantic)
        {
            return if self.can_interact_in(root, shown.anchor, Interaction::Focus) {
                false
            } else {
                surface.shown = None;
                self.close_tooltip(root, shown)
            };
        }

        surface.suppressed_focus.retain(|id| {
            self.tooltip_focus_candidates(root)
                .any(|(anchor, _)| anchor == *id)
        });
        if surface
            .shown
            .is_some_and(|shown| self.tooltip_contains_focus(root, shown))
        {
            return false;
        }
        let focus = self
            .tooltip_focus_candidates(root)
            .find(|(id, _)| !surface.suppressed_focus.contains(id));
        if let Some((anchor, seat)) = focus {
            surface.pending = None;
            if let Some(shown) = surface
                .shown
                .as_mut()
                .filter(|shown| shown.anchor == anchor)
            {
                shown.trigger = Trigger::Focus;
                return false;
            }
            if !self.can_open_focus_tooltip(anchor, surface.shown) {
                return self.close_for_transfer(root, surface, now);
            }
            let closed = self.close_for_transfer(root, surface, now);
            surface.shown = self.open_tooltip(
                root,
                anchor,
                self.tooltips.providers[&anchor],
                Trigger::Focus,
                seat,
            );
            if surface.shown.is_some() {
                surface.warm_until = None;
            }
            return closed || surface.shown.is_some();
        }

        let hover = self.tooltip_candidate(root);
        if let Some(shown) = surface.shown
            && (self.tooltips.providers[&shown.anchor].spec.interactive
                && self
                    .hovered_trigger(root, |node| self.is_within(node, shown.content))
                    .is_some()
                || matches!(shown.trigger, Trigger::Hover { sample, .. } if hover.map_or_else(
                    || self.tooltip_bridge_contains(root, shown, sample.pointer),
                    |(hover, _)| sample.same_trigger(hover),
                )))
        {
            return false;
        }
        let closed = self.close_for_transfer(root, surface, now);
        let Some((hover, provider)) = hover else {
            surface.pending = None;
            surface.suppressed_hover = None;
            return closed;
        };
        let jitter = finite(provider.spec.jitter).max(0.0);
        if surface
            .suppressed_hover
            .is_some_and(|last| last.within_jitter(hover, jitter))
        {
            return closed;
        }
        surface.suppressed_hover = None;
        let previous = surface
            .pending
            .take()
            .filter(|pending| pending.hover.within_jitter(hover, jitter));
        let deadline_ns = previous.as_ref().map_or_else(
            || dwell_start.saturating_add(seconds_to_ns(provider.spec.dwell_seconds)),
            |pending| pending.deadline_ns,
        );
        let warm =
            surface.warm_until.is_some() && surface.warm_mount == self.mount_scope(hover.anchor);
        if now < deadline_ns && !warm {
            surface.pending = previous.or_else(|| {
                let Ok(timer) = self.reserve_mount_timer(hover.anchor) else {
                    return None;
                };
                Some(Pending {
                    hover,
                    deadline_ns,
                    _timer: timer,
                })
            });
            return closed;
        }
        drop(previous);
        surface.shown = self.open_tooltip(
            root,
            hover.anchor,
            provider,
            Trigger::Hover {
                sample: hover,
                warm,
            },
            hover.seat.seat,
        );
        if surface.shown.is_some() {
            surface.warm_until = None;
        }
        closed || surface.shown.is_some()
    }

    fn close_for_transfer(
        &mut self,
        root: NodeId,
        surface: &mut SurfaceTooltips,
        now: u64,
    ) -> bool {
        if let Some(shown) = surface.shown.take()
            && self.close_tooltip(root, shown)
        {
            surface.warm_until = Some(now.saturating_add(WARM_GRACE_NS));
            surface.warm_mount = self.mount_scope(shown.anchor);
            return true;
        }
        false
    }

    fn tooltip_bridge_contains(&self, root: NodeId, shown: Shown, pointer: PointerId) -> bool {
        if self.active_input_device() != pointer.device()
            || !self.window_has_focus(root)
            || !self.can_interact_in(root, shown.anchor, Interaction::Pointer)
        {
            return false;
        }
        let interactive = self.tooltips.providers[&shown.anchor].spec.interactive;
        if interactive && self.pointer_hits_layer(root, pointer, shown.content) {
            return true;
        }
        let Some(point) = self.pointer_point_in(root, pointer) else {
            return false;
        };
        let Some(anchor) = self.visible_anchor_bounds(root, shown.anchor) else {
            return false;
        };
        let Some(placement) = self.layer_placement(shown.content) else {
            return false;
        };
        let Some(popup) = self
            .bounds(shown.content)
            .and_then(|bounds| self.visible_rect(shown.content, bounds))
        else {
            return false;
        };
        if interactive && popup.contains(point[0], point[1]) {
            return false;
        }
        crate::input::SafeCorridor::rect_poly_contains(anchor, popup, placement.side, point)
    }
}

#[cfg(test)]
mod tests {
    use fret_render::Rect;

    #[test]
    fn hover_bridges_widen_toward_the_popup_on_all_four_sides() {
        use crate::behaviors::PlacementSide::{Above, Below, Left, Right};

        for (side, anchor, popup, near_anchor, near_popup) in [
            (
                Above,
                Rect::new(10.0, 30.0, 10.0, 10.0),
                Rect::new(40.0, 0.0, 50.0, 20.0),
                [20.0, 27.5],
                [50.0, 22.5],
            ),
            (
                Below,
                Rect::new(10.0, 20.0, 10.0, 10.0),
                Rect::new(40.0, 40.0, 50.0, 20.0),
                [20.0, 32.5],
                [50.0, 37.5],
            ),
            (
                Left,
                Rect::new(30.0, 10.0, 10.0, 10.0),
                Rect::new(0.0, 40.0, 20.0, 50.0),
                [27.5, 20.0],
                [22.5, 50.0],
            ),
            (
                Right,
                Rect::new(20.0, 10.0, 10.0, 10.0),
                Rect::new(40.0, 40.0, 20.0, 50.0),
                [32.5, 20.0],
                [37.5, 50.0],
            ),
        ] {
            assert!(
                crate::input::SafeCorridor::rect_poly_contains(anchor, popup, side, near_anchor),
                "{side:?}"
            );
            assert!(
                crate::input::SafeCorridor::rect_poly_contains(anchor, popup, side, near_popup),
                "{side:?}"
            );
            let cross = usize::from(matches!(side, Left | Right));
            let mut outside = near_anchor;
            outside[cross] = near_popup[cross];
            assert!(
                !crate::input::SafeCorridor::rect_poly_contains(anchor, popup, side, outside),
                "{side:?}"
            );
        }
    }
}
