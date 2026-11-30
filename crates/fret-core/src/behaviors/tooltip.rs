//! Clock-driven tooltip behavior for native and embedded surfaces.

use rustc_hash::FxHashMap;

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
    root: NodeId,
    anchor: NodeId,
    pointer: PointerId,
    origin: [f32; 2],
    elapsed: f32,
}

impl Hover {
    fn same_trigger(self, other: Self) -> bool {
        (self.root, self.anchor, self.pointer) == (other.root, other.anchor, other.pointer)
    }

    fn within_jitter(self, next: Self, jitter: f32) -> bool {
        self.same_trigger(next)
            && (self.origin[0] - next.origin[0]).hypot(self.origin[1] - next.origin[1]) <= jitter
    }
}

#[derive(Debug, Clone, Copy)]
struct Shown {
    root: NodeId,
    anchor: NodeId,
    content: NodeId,
    hover: Option<Hover>,
}

#[derive(Debug, Default)]
pub(crate) struct TooltipState {
    providers: FxHashMap<NodeId, Provider>,
    anchors: FxHashMap<NodeId, NodeId>,
    pending: Option<Hover>,
    shown: Option<Shown>,
    suppressed: Option<Hover>,
    dirty: bool,
}

impl UiTree {
    /// Registers retained tooltip content for a trigger. The manager controls its display.
    pub fn set_tooltip(&mut self, anchor: NodeId, spec: Option<Tooltip>) -> Result<(), TreeError> {
        let provider = if let Some(spec) = spec {
            self.kind(anchor).ok_or(TreeError::MissingNode)?;
            let display = self
                .style(spec.content)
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
        self.remove_tooltip(anchor);
        if let Some(provider) = provider {
            self.style_mut(provider.spec.content, |style| style.display = Display::None)?;
            self.tooltips.anchors.insert(provider.spec.content, anchor);
            self.tooltips.providers.insert(anchor, provider);
            self.tooltips.dirty = true;
            self.mark_semantics(anchor);
        }
        Ok(())
    }

    pub(crate) fn remove_tooltip(&mut self, node: NodeId) {
        let anchor = self.tooltips.anchors.get(&node).copied().unwrap_or(node);
        if let Some(provider) = self.tooltips.providers.remove(&anchor) {
            self.tooltips.anchors.remove(&provider.spec.content);
            if self
                .tooltips
                .shown
                .is_some_and(|shown| shown.anchor == anchor)
            {
                self.hide_tooltip();
            }
            self.tooltips.pending = self.tooltips.pending.filter(|hover| hover.anchor != anchor);
            self.tooltips.suppressed = self
                .tooltips
                .suppressed
                .filter(|hover| hover.anchor != anchor);
            self.mark_semantics(anchor);
        }
    }

    pub(crate) fn has_tooltip(&self, anchor: NodeId) -> bool {
        self.tooltips.providers.contains_key(&anchor)
    }

    pub(crate) fn tooltip_hover_changed(&mut self) {
        self.tooltips.dirty |= !self.tooltips.providers.is_empty();
    }

    pub(crate) fn has_tooltip_work(&self) -> bool {
        self.input.root.is_some() && (self.tooltips.dirty || self.tooltips.pending.is_some())
    }

    fn tooltip_candidate(&self, root: NodeId) -> Option<(Hover, Provider)> {
        let (pointer, anchor, origin) =
            self.hovered_trigger(root, |id| self.tooltips.providers.contains_key(&id))?;
        Some((
            Hover {
                root,
                anchor,
                pointer,
                origin,
                elapsed: 0.0,
            },
            self.tooltips.providers[&anchor],
        ))
    }

    fn hide_tooltip(&mut self) -> bool {
        self.tooltips
            .shown
            .take()
            .is_some_and(|shown| self.tooltip_is_open(shown) && self.close_layer(shown.content))
    }

    fn tooltip_is_open(&self, shown: Shown) -> bool {
        self.layers().surface(shown.content) == Some(shown.root)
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
    ) -> bool {
        let spec = provider.spec;
        let Some(display) = self.style(spec.content).map(|style| style.display) else {
            return false;
        };
        if self.layers().contains(spec.content) {
            return false;
        }
        let _ = self.style_mut(spec.content, |style| style.display = provider.display);
        let layer = Layer::new(spec.content, LayerKind::Tooltip).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement = Some(spec.placement);
            layer.hide_on_close = true;
        });
        if self.open_layer(root, layer).is_err() {
            let _ = self.style_mut(spec.content, |style| style.display = display);
            return false;
        }
        self.tooltips.shown = Some(Shown {
            root,
            anchor,
            content: spec.content,
            hover,
        });
        true
    }

    pub(crate) fn show_semantic_tooltip(&mut self, root: NodeId, anchor: NodeId) -> bool {
        let Some(&provider) = self.tooltips.providers.get(&anchor) else {
            return false;
        };
        if let Some(shown) = self.tooltips.shown.filter(|shown| {
            shown.root == root && shown.anchor == anchor && self.tooltip_is_open(*shown)
        }) {
            self.tooltips.shown = Some(Shown {
                hover: None,
                ..shown
            });
        } else {
            self.hide_tooltip();
            if !self.open_tooltip(root, anchor, provider, None) {
                return false;
            }
        }
        self.tooltips.pending = None;
        self.tooltips.suppressed = None;
        true
    }

    pub(crate) fn hide_semantic_tooltip(&mut self, root: NodeId, anchor: NodeId) -> bool {
        if !self
            .tooltips
            .shown
            .is_some_and(|shown| shown.root == root && shown.anchor == anchor)
        {
            return false;
        }
        self.tooltips.suppressed = self
            .tooltip_candidate(root)
            .map(|(hover, _)| hover)
            .filter(|hover| hover.anchor == anchor);
        self.hide_tooltip()
    }

    pub(crate) fn cancel_tooltip(&mut self, root: NodeId) {
        if self.tooltips.shown.is_some_and(|shown| {
            shown.hover.is_none() && shown.root != root && self.tooltip_is_open(shown)
        }) {
            return;
        }
        self.tooltips.suppressed = self
            .tooltip_candidate(root)
            .map(|(hover, _)| hover)
            .or(self.tooltips.pending)
            .or(self.tooltips.shown.and_then(|shown| shown.hover));
        self.tooltips.pending = None;
        self.tooltips.dirty = false;
        self.hide_tooltip();
    }

    /// Advances hover dwell with a caller-controlled clock and reports layer changes.
    #[must_use]
    pub fn tick_tooltips(&mut self, root: NodeId, dt: f32) -> bool {
        self.tooltips.dirty = false;
        if let Some(shown) = self.tooltips.shown.filter(|shown| shown.hover.is_none()) {
            if self.tooltip_is_open(shown) {
                if shown.root != root
                    || self.can_interact_in(root, shown.anchor, Interaction::Focus)
                {
                    return false;
                }
                return self.hide_tooltip();
            }
            self.tooltips.shown = None;
        }
        let Some((hover, provider)) = self.tooltip_candidate(root) else {
            self.tooltips.pending = None;
            self.tooltips.suppressed = None;
            return self.hide_tooltip();
        };
        let jitter = finite(provider.spec.jitter).max(0.0);
        if self
            .tooltips
            .suppressed
            .is_some_and(|last| last.within_jitter(hover, jitter))
        {
            return false;
        }
        self.tooltips.suppressed = None;
        if self.tooltips.shown.is_some_and(|shown| {
            shown.hover.is_some_and(|last| last.same_trigger(hover))
                && self.layers().contains(shown.content)
        }) {
            return false;
        }
        let warm = self.hide_tooltip();
        let mut pending = self
            .tooltips
            .pending
            .filter(|last| last.within_jitter(hover, jitter))
            .unwrap_or(hover);
        pending.elapsed += finite(dt).max(0.0);
        if !warm && pending.elapsed < finite(provider.spec.dwell_seconds).max(0.0) {
            self.tooltips.pending = Some(pending);
            return false;
        }
        self.tooltips.pending = None;
        let opened = self.open_tooltip(root, hover.anchor, provider, Some(hover));
        warm || opened
    }
}
