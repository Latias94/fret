//! Clock-driven tooltip behavior for native and embedded surfaces.

use fret_render::Rect;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{
    FocusCause, Interaction, Layer, LayerKind, MountTimer, Placement, PlacementSide,
    PlacementTarget, finite, rect_axes,
};
use crate::{NodeId, PointerId, TreeError, UiTree, layout::Display};

const WARM_GRACE_SECONDS: f32 = 0.4;

/// A retained content subtree and its hover timing in seconds and logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tooltip {
    pub content: NodeId,
    pub dwell_seconds: f32,
    pub jitter: f32,
    pub placement: Placement,
    pub interactive: bool,
}

impl Tooltip {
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

#[derive(Debug, Clone, Copy)]
struct Hover {
    anchor: NodeId,
    pointer: PointerId,
    origin: [f32; 2],
    elapsed: f32,
}

impl Hover {
    fn same_trigger(self, other: Self) -> bool {
        (self.anchor, self.pointer) == (other.anchor, other.pointer)
    }

    fn within_jitter(self, next: Self, jitter: f32) -> bool {
        self.same_trigger(next)
            && (self.origin[0] - next.origin[0]).hypot(self.origin[1] - next.origin[1]) <= jitter
    }
}

#[derive(Debug, Clone, Copy)]
struct Shown {
    anchor: NodeId,
    content: NodeId,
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
    pending: Option<Hover>,
    pending_timer: Option<MountTimer>,
    shown: Option<Shown>,
    suppressed_hover: Option<Hover>,
    suppressed_focus: SmallVec<[NodeId; 2]>,
    warm_remaining: f32,
    warm_mount: Option<NodeId>,
}

impl SurfaceTooltips {
    fn is_empty(&self) -> bool {
        self.pending.is_none()
            && self.shown.is_none()
            && self.suppressed_hover.is_none()
            && self.suppressed_focus.is_empty()
            && self.warm_remaining == 0.0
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
                .display;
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
        self.tooltips
            .providers
            .get_mut(&anchor)
            .expect("registered tooltip")
            .owned = true;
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
                if surface.pending.is_some_and(|hover| hover.anchor == anchor) {
                    surface.pending = None;
                    surface.pending_timer = None;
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
        let rescan = self.tooltips.rescan;
        self.tooltips.surfaces.iter().any(|(&root, surface)| {
            surface.pending.is_some()
                || surface.warm_remaining > 0.0
                || rescan && (surface.suppressed_hover.is_some() || surface.shown.is_some())
                || surface
                    .suppressed_focus
                    .iter()
                    .any(|anchor| !self.tooltip_focus_candidates(root).any(|id| id == *anchor))
                || surface.tracked_focus().is_some_and(|anchor| {
                    !self.tooltip_focus_candidates(root).any(|id| id == anchor)
                        && !surface
                            .shown
                            .is_some_and(|shown| self.tooltip_contains_focus(root, shown))
                })
        }) || rescan && self.pointer_surfaces().next().is_some()
            || self.tooltip_focus_roots().any(|root| {
                let surface = self.tooltips.surfaces.get(&root);
                if surface
                    .and_then(|s| s.shown)
                    .is_some_and(|shown| matches!(shown.trigger, Trigger::Semantic))
                {
                    return false;
                }
                self.tooltip_focus_candidates(root)
                    .find(|focus| {
                        surface.is_none_or(|surface| {
                            !surface.suppressed_focus.contains(focus)
                                && !surface
                                    .shown
                                    .is_some_and(|shown| self.tooltip_contains_focus(root, shown))
                        })
                    })
                    .is_some_and(|focus| {
                        surface.and_then(SurfaceTooltips::tracked_focus) != Some(focus)
                    })
            })
    }

    pub(crate) fn tooltip_wake_after(&self, root: NodeId) -> Option<f32> {
        if self.tooltips.providers.is_empty() {
            return None;
        }
        let surface = self.tooltips.surfaces.get(&root);
        if let Some(pending) = surface.and_then(|surface| surface.pending)
            && let Some((candidate, provider)) = self.tooltip_candidate(root)
            && pending.within_jitter(candidate, finite(provider.spec.jitter).max(0.0))
        {
            return Some((finite(provider.spec.dwell_seconds) - pending.elapsed).max(0.0));
        }
        let focus_update = self.tooltip_focus_candidates(root).any(|focus| {
            surface.is_none_or(|surface| {
                surface.tracked_focus() != Some(focus)
                    && !surface.suppressed_focus.contains(&focus)
                    && !surface.shown.is_some_and(|shown| {
                        matches!(shown.trigger, Trigger::Semantic)
                            || self.tooltip_contains_focus(root, shown)
                    })
            })
        });
        let hover_update =
            self.tooltips.rescan && self.pointer_surfaces().any(|surface| surface == root);
        let pending_cleanup = surface.is_some_and(|surface| {
            surface.pending.is_some()
                || surface.tracked_focus().is_some_and(|anchor| {
                    !self.tooltip_focus_candidates(root).any(|id| id == anchor)
                        && !surface
                            .shown
                            .is_some_and(|shown| self.tooltip_contains_focus(root, shown))
                })
        });
        (focus_update || hover_update || pending_cleanup).then_some(0.0)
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
        let (pointer, anchor, origin) = self.hovered_trigger(root, |id| {
            self.tooltips.providers.contains_key(&id)
                && self.can_interact_in(root, id, Interaction::Pointer)
        })?;
        Some((
            Hover {
                anchor,
                pointer,
                origin,
                elapsed: 0.0,
            },
            self.tooltips.providers[&anchor],
        ))
    }

    fn tooltip_focus_candidates(&self, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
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
            .then_some(anchor)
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

    fn open_tooltip(
        &mut self,
        root: NodeId,
        anchor: NodeId,
        provider: Provider,
        trigger: Trigger,
    ) -> Option<Shown> {
        let spec = provider.spec;
        let display = self.styles.flags.get(spec.content)?.display;
        if self.layers().contains(spec.content)
            || self.visible_anchor_bounds(root, anchor).is_none()
        {
            return None;
        }
        let _ = self.style_mut(spec.content, |style| style.display = provider.display);
        let layer = Layer::new(spec.content, LayerKind::Tooltip).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement_target = Some(PlacementTarget::Anchor(anchor));
            layer.placement = Some(spec.placement);
            layer.occlude = spec.interactive;
            layer.safe_corridor = spec.interactive;
            layer.hide_when_detached = true;
            layer.hide_on_close = true;
        });
        if self.open_layer(root, layer).is_err() {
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
        let shown = if let Some(shown) =
            previous.filter(|shown| shown.anchor == anchor && self.tooltip_is_open(root, *shown))
        {
            Some(Shown {
                trigger: Trigger::Semantic,
                ..shown
            })
        } else {
            if let Some(shown) = previous {
                self.close_tooltip(root, shown);
            }
            self.open_tooltip(root, anchor, provider, Trigger::Semantic)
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

    pub(crate) fn dismiss_visible_tooltip(&mut self, root: NodeId, target: Option<NodeId>) -> bool {
        let opened = self
            .tooltips
            .surfaces
            .get(&root)
            .and_then(|surface| surface.shown)
            .is_some_and(|shown| {
                self.tooltip_is_open(root, shown)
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
    ) {
        if let Some(surface) = self.tooltips.surfaces.get(&root)
            && let Some(anchor) = surface
                .shown
                .map(|shown| shown.anchor)
                .or(surface.pending.map(|hover| hover.anchor))
            && self
                .mount_scope(anchor)
                .is_some_and(|owner| target.and_then(|node| self.mount_scope(node)) != Some(owner))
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
            .or(surface.pending)
            .or_else(|| match surface.shown?.trigger {
                Trigger::Hover { sample, .. } => Some(sample),
                _ => None,
            })
            .or(surface.suppressed_hover);
        let new_anchor = new_focus.and_then(|id| self.tooltip_anchor_for_focus(id));
        let suppressed_focus = self
            .tooltip_focus_candidates(root)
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

    /// Advances hover dwell and warm transfer with a caller-controlled clock.
    #[must_use]
    pub fn tick_tooltips(&mut self, root: NodeId, dt: f32) -> bool {
        if self.tooltips.providers.is_empty() {
            return false;
        }
        let mut surface = self.tooltips.surfaces.remove(&root).unwrap_or_default();
        let changed = self.tick_surface_tooltip(root, dt, &mut surface);
        if surface.pending.is_none() {
            surface.pending_timer = None;
        }
        self.tooltips.store(root, surface);
        changed
    }

    fn tick_surface_tooltip(
        &mut self,
        root: NodeId,
        dt: f32,
        surface: &mut SurfaceTooltips,
    ) -> bool {
        let dt = finite(dt).max(0.0);
        surface.warm_remaining = (surface.warm_remaining - dt).max(0.0);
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
                .any(|anchor| anchor == *id)
        });
        if surface
            .shown
            .is_some_and(|shown| self.tooltip_contains_focus(root, shown))
        {
            return false;
        }
        let focus = self
            .tooltip_focus_candidates(root)
            .find(|id| !surface.suppressed_focus.contains(id));
        if let Some(anchor) = focus {
            surface.pending = None;
            if let Some(shown) = surface
                .shown
                .as_mut()
                .filter(|shown| shown.anchor == anchor)
            {
                shown.trigger = Trigger::Focus;
                return false;
            }
            let closed = self.close_for_transfer(root, surface);
            surface.shown = self.open_tooltip(
                root,
                anchor,
                self.tooltips.providers[&anchor],
                Trigger::Focus,
            );
            if surface.shown.is_some() {
                surface.warm_remaining = 0.0;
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
        let closed = self.close_for_transfer(root, surface);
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
            .filter(|last| last.within_jitter(hover, jitter));
        let mut pending = previous.unwrap_or(hover);
        pending.elapsed += dt;
        let dwelling = pending.elapsed < finite(provider.spec.dwell_seconds).max(0.0);
        let warm =
            surface.warm_remaining > 0.0 && surface.warm_mount == self.mount_scope(hover.anchor);
        if dwelling && !warm {
            if previous.is_none() {
                surface.pending_timer = None;
                let Ok(timer) = self.reserve_mount_timer(hover.anchor) else {
                    surface.pending = None;
                    return closed;
                };
                surface.pending_timer = timer;
            }
            surface.pending = Some(pending);
            return closed;
        }
        surface.pending = None;
        surface.shown = self.open_tooltip(
            root,
            hover.anchor,
            provider,
            Trigger::Hover {
                sample: hover,
                warm,
            },
        );
        if surface.shown.is_some() {
            surface.warm_remaining = 0.0;
        }
        closed || surface.shown.is_some()
    }

    fn close_for_transfer(&mut self, root: NodeId, surface: &mut SurfaceTooltips) -> bool {
        if let Some(shown) = surface.shown.take()
            && self.close_tooltip(root, shown)
        {
            surface.warm_remaining = WARM_GRACE_SECONDS;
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
        hover_bridge_contains(anchor, popup, placement.side, point)
    }
}

fn hover_bridge_contains(anchor: Rect, popup: Rect, side: PlacementSide, point: [f32; 2]) -> bool {
    if popup.contains(point[0], point[1]) {
        return true;
    }
    let axis = usize::from(matches!(side, PlacementSide::Above | PlacementSide::Below));
    let [a, p] = [anchor, popup].map(rect_axes);
    let [a0, a_size] = a[axis];
    let [p0, p_size] = p[axis];
    let (anchor_edge, gap) = match side {
        PlacementSide::Below | PlacementSide::Right => (a0 + a_size, p0 - (a0 + a_size)),
        PlacementSide::Above | PlacementSide::Left => (a0, a0 - (p0 + p_size)),
    };
    if gap <= 0.0 {
        return false;
    }
    let distance = match side {
        PlacementSide::Below | PlacementSide::Right => point[axis] - anchor_edge,
        PlacementSide::Above | PlacementSide::Left => anchor_edge - point[axis],
    };
    let progress = distance / gap;
    if !(0.0..=1.0).contains(&progress) {
        return false;
    }
    let cross = 1 - axis;
    let [a0, a_size] = a[cross];
    let [p0, p_size] = p[cross];
    let start = a0 + (p0 - a0) * progress;
    let size = a_size + (p_size - a_size) * progress;
    (start..=start + size).contains(&point[cross])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_bridges_widen_toward_the_popup_on_all_four_sides() {
        use PlacementSide::{Above, Below, Left, Right};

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
                hover_bridge_contains(anchor, popup, side, near_anchor),
                "{side:?}"
            );
            assert!(
                hover_bridge_contains(anchor, popup, side, near_popup),
                "{side:?}"
            );
            let cross = usize::from(matches!(side, Left | Right));
            let mut outside = near_anchor;
            outside[cross] = near_popup[cross];
            assert!(
                !hover_bridge_contains(anchor, popup, side, outside),
                "{side:?}"
            );
        }
    }
}
