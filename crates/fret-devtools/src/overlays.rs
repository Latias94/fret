use std::{collections::BTreeMap, iter::successors};

use fret_core::{
    DirtyFlags, NodeId, UiTree, observe::InvalidationCause, semantics::SemanticsFlags,
};
use fret_data::DataStore;
use fret_render::{BatchBreakReason, Color, Rect};

use crate::{
    elements::is_subject,
    observe::Invalidation,
    skin::{self, Panel},
    valid_rect,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayToggles {
    pub box_model: bool,
    pub clips: bool,
    pub dirty: bool,
    pub batches: bool,
}

impl Default for OverlayToggles {
    fn default() -> Self {
        Self {
            box_model: true,
            clips: false,
            dirty: false,
            batches: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BatchTrace {
    pub rect: Rect,
    pub instance_start: u32,
    pub reason: BatchBreakReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Margin,
    Border,
    Padding,
    Content,
    Clip {
        axes: [bool; 2],
    },
    Dirty {
        flags: DirtyFlags,
        last_cause: InvalidationCause,
        count: usize,
    },
    Batch {
        reason: BatchBreakReason,
        instance_start: u32,
    },
}

impl OverlayKind {
    fn tint(self) -> &'static str {
        match self {
            Self::Margin => skin::MARGIN_COLOR,
            Self::Border => skin::BORDER_COLOR,
            Self::Padding => skin::PADDING_COLOR,
            Self::Content => skin::CONTENT_COLOR,
            Self::Clip { .. } => skin::CLIP_COLOR,
            Self::Dirty { .. } => skin::DIRTY_COLOR,
            Self::Batch { .. } => skin::BATCH_COLOR,
        }
    }
}

/// A mark in the inspected surface's logical coordinates, with its current skin tint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayDescriptor {
    pub node: Option<NodeId>,
    pub kind: OverlayKind,
    pub rect: Rect,
    pub color: Option<Color>,
}

#[derive(Default)]
pub(crate) struct Overlays {
    pub toggles: OverlayToggles,
    batches: Vec<BatchTrace>,
}

impl Overlays {
    pub fn set_toggles(&mut self, toggles: OverlayToggles) {
        self.toggles = toggles;
        if !toggles.batches {
            self.batches.clear();
        }
    }

    pub fn set_batches(&mut self, batches: impl IntoIterator<Item = BatchTrace>) {
        if self.toggles.batches {
            self.batches.clear();
            self.batches.extend(
                batches
                    .into_iter()
                    .filter(|mark| valid_rect(mark.rect))
                    .take(512),
            );
        }
    }

    pub fn descriptors(
        &self,
        tree: &UiTree,
        store: &DataStore,
        panel: &Panel,
        surface: NodeId,
        selected: Option<NodeId>,
        invalidations: impl Iterator<Item = Invalidation>,
    ) -> Vec<OverlayDescriptor> {
        let Some(viewport) = tree.visual_bounds(surface).filter(|&rect| valid_rect(rect)) else {
            return Vec::new();
        };
        let painted = |node| {
            is_subject(tree, surface, node)
                && !tree.semantic_flags(node).contains(SemanticsFlags::HIDDEN)
        };
        let mut marks = Vec::new();
        let mut mark = |node, kind: OverlayKind, rect: Rect| {
            if let Some(rect) = rect.intersection(viewport).filter(|&rect| valid_rect(rect)) {
                marks.push(OverlayDescriptor {
                    node,
                    kind,
                    rect,
                    color: panel.tint(tree, store, kind.tint()),
                });
            }
        };
        if self.toggles.dirty {
            let mut dirty = BTreeMap::<_, (DirtyFlags, InvalidationCause, usize)>::new();
            for event in invalidations {
                let item = dirty
                    .entry(event.node)
                    .or_insert((DirtyFlags::empty(), event.cause, 0));
                item.0 |= event.flags;
                item.1 = event.cause;
                item.2 += 1;
            }
            for (node, (flags, last_cause, count)) in dirty {
                if painted(node)
                    && let Some(rect) = tree.visual_bounds(node)
                {
                    mark(
                        Some(node),
                        OverlayKind::Dirty {
                            flags,
                            last_cause,
                            count,
                        },
                        rect,
                    );
                }
            }
        }
        for batch in &self.batches {
            mark(
                None,
                OverlayKind::Batch {
                    reason: batch.reason,
                    instance_start: batch.instance_start,
                },
                batch.rect,
            );
        }
        if let Some(selected) = selected.filter(|&node| painted(node)) {
            if self.toggles.clips {
                for node in successors(Some(selected), |&node| {
                    tree.parent(node)
                        .filter(|_| tree.layer_surface(node).is_none())
                }) {
                    let axes = tree.clip_axes(node);
                    if let Some(rect) = clip_bounds(tree, node, axes, viewport) {
                        mark(Some(node), OverlayKind::Clip { axes }, rect);
                    }
                    if node == surface {
                        break;
                    }
                }
            }
            if self.toggles.box_model
                && let Some(boxes) = tree.box_model(selected)
            {
                let kinds = [
                    OverlayKind::Margin,
                    OverlayKind::Border,
                    OverlayKind::Padding,
                    OverlayKind::Content,
                ];
                for (kind, rect) in kinds.into_iter().zip(boxes.rects()) {
                    mark(Some(selected), kind, rect);
                }
            }
        }
        marks
    }
}

fn clip_bounds(tree: &UiTree, node: NodeId, axes: [bool; 2], viewport: Rect) -> Option<Rect> {
    match axes {
        [false, false] => None,
        [true, true] => Some(tree.box_model(node)?.padding),
        [x, y] => {
            let bounds = tree.local_bounds(node)?;
            let world = tree.world_homography(node)?;
            let visible = world.inverse()?.bounds(viewport)?;
            world.bounds(Rect::new(
                if x { 0.0 } else { visible.x },
                if y { 0.0 } else { visible.y },
                if x { bounds.width } else { visible.width },
                if y { bounds.height } else { visible.height },
            ))
        }
    }
}
