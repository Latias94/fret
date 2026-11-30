//! Clock-driven tooltip behavior for native and embedded surfaces.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{Interaction, Layer, LayerKind, Placement, finite};
use crate::{NodeId, PointerId, TreeError, UiTree, layout::Display};

/// A retained content subtree and its hover timing in seconds and logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tooltip {
    pub content: NodeId,
    pub dwell_seconds: f32,
    pub jitter: f32,
    pub placement: Placement,
}

impl Tooltip {
    pub fn new(content: NodeId) -> Self {
        Self {
            content,
            dwell_seconds: 0.45,
            jitter: 5.0,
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
    hover: Option<Hover>,
}

#[derive(Debug, Default)]
struct SurfaceTooltips {
    pending: Option<Hover>,
    shown: Option<Shown>,
    suppressed: Option<Hover>,
}

impl SurfaceTooltips {
    fn is_empty(&self) -> bool {
        self.pending.is_none() && self.shown.is_none() && self.suppressed.is_none()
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
            Some(Provider { spec, display })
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
            self.tooltips.surfaces.retain(|_, surface| {
                surface.pending = surface.pending.filter(|hover| hover.anchor != anchor);
                surface.shown = surface.shown.filter(|shown| shown.anchor != anchor);
                surface.suppressed = surface.suppressed.filter(|hover| hover.anchor != anchor);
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
        let rescan = self.tooltips.rescan;
        !self.tooltips.providers.is_empty()
            && (self.tooltips.surfaces.values().any(|surface| {
                surface.pending.is_some()
                    || rescan
                        && (surface.suppressed.is_some()
                            || surface.shown.is_some_and(|shown| shown.hover.is_some()))
            }) || rescan && self.pointer_surfaces().next().is_some())
    }

    pub(crate) fn tick_all_tooltips(&mut self, dt: f32) -> bool {
        if !self.has_tooltip_work() {
            return false;
        }
        self.tooltips.rescan = false;
        let mut roots: SmallVec<[_; 4]> = self.tooltips.surfaces.keys().copied().collect();
        for root in self.pointer_surfaces() {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        let mut changed = false;
        for root in roots {
            changed |= self.tick_tooltips(root, dt);
        }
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
        self.tooltip_is_open(root, shown) && self.close_layer(shown.content)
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
        hover: Option<Hover>,
    ) -> Option<Shown> {
        let spec = provider.spec;
        let display = self.styles.flags.get(spec.content)?.display;
        if self.layers().contains(spec.content) {
            return None;
        }
        let _ = self.style_mut(spec.content, |style| style.display = provider.display);
        let layer = Layer::new(spec.content, LayerKind::Tooltip).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement = Some(spec.placement);
            layer.hide_on_close = true;
        });
        if self.open_layer(root, layer).is_err() {
            let _ = self.style_mut(spec.content, |style| style.display = display);
            return None;
        }
        Some(Shown {
            anchor,
            content: spec.content,
            hover,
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
                hover: None,
                ..shown
            })
        } else {
            if let Some(shown) = previous {
                self.close_tooltip(root, shown);
            }
            self.open_tooltip(root, anchor, provider, None)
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
        let suppressed = self
            .tooltip_candidate(root)
            .map(|(hover, _)| hover)
            .filter(|hover| hover.anchor == anchor);
        self.tooltips.surfaces.remove(&root);
        let closed = self.close_tooltip(root, shown);
        self.tooltips.store(
            root,
            SurfaceTooltips {
                suppressed,
                ..SurfaceTooltips::default()
            },
        );
        closed
    }

    pub(crate) fn cancel_tooltip(&mut self, root: NodeId) {
        let surface = self.tooltips.surfaces.remove(&root).unwrap_or_default();
        let suppressed = self
            .tooltip_candidate(root)
            .map(|(hover, _)| hover)
            .or(surface.pending)
            .or(surface.shown.and_then(|shown| shown.hover));
        if let Some(shown) = surface.shown {
            self.close_tooltip(root, shown);
        }
        self.tooltips.store(
            root,
            SurfaceTooltips {
                suppressed,
                ..SurfaceTooltips::default()
            },
        );
    }

    /// Advances hover dwell with a caller-controlled clock and reports layer changes.
    #[must_use]
    pub fn tick_tooltips(&mut self, root: NodeId, dt: f32) -> bool {
        if self.tooltips.providers.is_empty() {
            return false;
        }
        let mut surface = self.tooltips.surfaces.remove(&root).unwrap_or_default();
        let changed = self.tick_surface_tooltip(root, dt, &mut surface);
        self.tooltips.store(root, surface);
        changed
    }

    fn tick_surface_tooltip(
        &mut self,
        root: NodeId,
        dt: f32,
        surface: &mut SurfaceTooltips,
    ) -> bool {
        if let Some(shown) = surface.shown.filter(|shown| shown.hover.is_none()) {
            if self.tooltip_is_open(root, shown) {
                if self.can_interact_in(root, shown.anchor, Interaction::Focus) {
                    return false;
                }
                surface.shown = None;
                return self.close_tooltip(root, shown);
            }
            surface.shown = None;
        }
        let Some((hover, provider)) = self.tooltip_candidate(root) else {
            surface.pending = None;
            surface.suppressed = None;
            return surface
                .shown
                .take()
                .is_some_and(|shown| self.close_tooltip(root, shown));
        };
        let jitter = finite(provider.spec.jitter).max(0.0);
        if surface
            .suppressed
            .is_some_and(|last| last.within_jitter(hover, jitter))
        {
            return false;
        }
        surface.suppressed = None;
        if surface.shown.is_some_and(|shown| {
            shown.hover.is_some_and(|last| last.same_trigger(hover))
                && self.tooltip_is_open(root, shown)
        }) {
            return false;
        }
        let warm = surface
            .shown
            .take()
            .is_some_and(|shown| self.close_tooltip(root, shown));
        let mut pending = surface
            .pending
            .filter(|last| last.within_jitter(hover, jitter))
            .unwrap_or(hover);
        pending.elapsed += finite(dt).max(0.0);
        if !warm && pending.elapsed < finite(provider.spec.dwell_seconds).max(0.0) {
            surface.pending = Some(pending);
            return false;
        }
        surface.pending = None;
        surface.shown = self.open_tooltip(root, hover.anchor, provider, Some(hover));
        warm || surface.shown.is_some()
    }
}
