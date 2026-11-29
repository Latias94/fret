//! Clock-driven tooltip behavior for native and embedded surfaces.

use rustc_hash::FxHashMap;

use super::{Layer, LayerKind, Placement, finite};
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

#[derive(Debug, Default)]
pub(crate) struct TooltipState {
    providers: FxHashMap<NodeId, Provider>,
    anchors: FxHashMap<NodeId, NodeId>,
    pending: Option<Hover>,
    shown: Option<(Hover, NodeId)>,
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
                .is_some_and(|(hover, _)| hover.anchor == anchor)
            {
                self.hide_tooltip();
            }
            self.tooltips.pending = self.tooltips.pending.filter(|hover| hover.anchor != anchor);
            self.tooltips.suppressed = self
                .tooltips
                .suppressed
                .filter(|hover| hover.anchor != anchor);
        }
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
            .is_some_and(|(_, root)| self.close_layer(root))
    }

    pub(crate) fn cancel_tooltip(&mut self, root: NodeId) {
        self.tooltips.suppressed = self
            .tooltip_candidate(root)
            .map(|(hover, _)| hover)
            .or(self.tooltips.pending)
            .or(self.tooltips.shown.map(|(hover, _)| hover));
        self.tooltips.pending = None;
        self.tooltips.dirty = false;
        self.hide_tooltip();
    }

    /// Advances hover dwell with a caller-controlled clock and reports layer changes.
    #[must_use]
    pub fn tick_tooltips(&mut self, root: NodeId, dt: f32) -> bool {
        self.tooltips.dirty = false;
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
        if self.tooltips.shown.is_some_and(|(last, content)| {
            last.same_trigger(hover) && self.layers().contains(content)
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
        let spec = provider.spec;
        let opened = self
            .style_mut(spec.content, |style| style.display = provider.display)
            .is_ok()
            && self
                .open_layer(
                    root,
                    Layer {
                        root: spec.content,
                        kind: LayerKind::Tooltip,
                        anchor: Some(hover.anchor),
                        placement: Some(spec.placement),
                        parent_layer: None,
                        light_dismiss: false,
                        click_through_dismiss: false,
                        block_shortcuts: false,
                        hide_on_close: true,
                    },
                )
                .is_ok();
        if opened {
            self.tooltips.shown = Some((hover, spec.content));
        }
        warm || opened
    }
}
