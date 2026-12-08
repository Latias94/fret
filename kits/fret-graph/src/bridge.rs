//! Jellyflow queries operate on Fret keys and pane-local samples.

use std::{hash::Hash, ops::Range, sync::Mutex};

use fret_canvas::ViewPanner;
use fret_render::Rect;
use jellyflow::{
    CanvasController, CanvasPoint, CanvasRect, CanvasSize, CanvasView, Graph, GraphId, GraphPolicy,
    HierarchicalSpatialIndex, ViewPoint, ViewSize,
};
use rustc_hash::FxHashSet;

use crate::{AutoPan, GraphPoint};

#[derive(Debug)]
pub(crate) struct SpatialLayer<Key> {
    index: HierarchicalSpatialIndex<Key>,
    unindexed: FxHashSet<Key>,
    scratch: Mutex<QueryScratch<Key>>,
}

impl<Key> Default for SpatialLayer<Key> {
    fn default() -> Self {
        Self {
            index: HierarchicalSpatialIndex::default(),
            unindexed: FxHashSet::default(),
            scratch: Mutex::default(),
        }
    }
}

impl<Key: Copy + Ord + Hash> SpatialLayer<Key> {
    pub(crate) fn upsert(&mut self, key: Key, bounds: Option<CanvasRect>) {
        if let Some(bounds) = bounds {
            self.index.upsert(key, bounds);
        } else {
            self.index.remove(key);
        }
        if self.index.contains(key) {
            self.unindexed.remove(&key);
        } else {
            self.unindexed.insert(key);
        }
    }

    pub(crate) fn remove(&mut self, key: Key) {
        self.index.remove(key);
        self.unindexed.remove(&key);
    }

    pub(crate) fn candidates<'layer>(
        &'layer self,
        bounds: Option<CanvasRect>,
        fallback: impl DoubleEndedIterator<Item = Key> + 'layer,
    ) -> impl DoubleEndedIterator<Item = Key> + 'layer {
        let keys = bounds.map(|bounds| {
            let mut scratch = std::mem::take(
                &mut *self
                    .scratch
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()),
            );
            self.index
                .query_rect_into(bounds, &mut scratch.keys, &mut scratch.seen);
            scratch.keys.extend(self.unindexed.iter().copied());
            scratch.keys.sort_unstable();
            QueryKeys {
                range: 0..scratch.keys.len(),
                scratch,
                pool: &self.scratch,
            }
        });
        let fallback = keys.is_none().then_some(fallback);
        keys.into_iter()
            .flatten()
            .chain(fallback.into_iter().flatten())
    }
}

#[derive(Debug)]
struct QueryScratch<Key> {
    keys: Vec<Key>,
    seen: FxHashSet<Key>,
}

impl<Key> Default for QueryScratch<Key> {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            seen: FxHashSet::default(),
        }
    }
}

struct QueryKeys<'layer, Key> {
    range: Range<usize>,
    scratch: QueryScratch<Key>,
    pool: &'layer Mutex<QueryScratch<Key>>,
}

impl<Key: Copy> Iterator for QueryKeys<'_, Key> {
    type Item = Key;

    fn next(&mut self) -> Option<Key> {
        self.range.next().map(|index| self.scratch.keys[index])
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.range.size_hint()
    }
}

impl<Key: Copy> DoubleEndedIterator for QueryKeys<'_, Key> {
    fn next_back(&mut self) -> Option<Key> {
        self.range.next_back().map(|index| self.scratch.keys[index])
    }
}

impl<Key> Drop for QueryKeys<'_, Key> {
    fn drop(&mut self) {
        let mut pool = self.pool.lock().unwrap_or_else(|error| error.into_inner());
        if self.scratch.keys.capacity() > pool.keys.capacity() {
            std::mem::swap(&mut pool.keys, &mut self.scratch.keys);
        }
        if self.scratch.seen.capacity() > pool.seen.capacity() {
            std::mem::swap(&mut pool.seen, &mut self.scratch.seen);
        }
    }
}

/// Includes rounding slack for projecting the card origin and size separately.
pub(crate) fn canvas_rect(rect: Rect) -> Option<CanvasRect> {
    let [left, top, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
    let [pad_x, pad_y] = [width, height].map(|extent| extent * f64::from(f32::EPSILON) * 2.0);
    canvas_bounds(
        [left - pad_x, top - pad_y],
        [left + width + pad_x, top + height + pad_y],
    )
}

pub(crate) fn canvas_bounds(min: [f64; 2], max: [f64; 2]) -> Option<CanvasRect> {
    let axis = |min: f64, max: f64| {
        let (mut start, mut end) = (min as f32, max as f32);
        if f64::from(start) > min {
            start = start.next_down();
        }
        if f64::from(end) < max {
            end = end.next_up();
        }
        let mut span = end - start;
        if f64::from(start) + f64::from(span) < f64::from(end) {
            span = span.next_up();
        }
        (min <= max && span.is_finite() && start.is_finite() && end.is_finite())
            .then_some((start, span))
    };
    let (left, width) = axis(min[0], max[0])?;
    let (top, height) = axis(min[1], max[1])?;
    let rect = CanvasRect::new(CanvasPoint::new(left, top), CanvasSize::new(width, height));
    rect.is_finite().then_some(rect)
}

pub(crate) fn query_bounds(view: &ViewPanner, screen: Rect, padding: f64) -> Option<CanvasRect> {
    // The final screen-space distance rounds to f32, including the subtraction at the threshold.
    let padding = padding * (1.0 + f64::from(f32::EPSILON));
    let lower = |value: f64| f64::from((value as f32).next_down());
    let upper = |value: f64| f64::from((value as f32).next_up());
    let [left, top, width, height] =
        [screen.x, screen.y, screen.width, screen.height].map(f64::from);
    // The inverse projection can round onto a cell boundary after the screen-space expansion.
    canvas_bounds(
        view.screen_to_data([lower(left - padding), lower(top - padding)])
            .map(f64::next_down),
        view.screen_to_data([upper(left + width + padding), upper(top + height + padding)])
            .map(f64::next_up),
    )
}

pub(crate) fn screen_distance(from: GraphPoint, to: GraphPoint) -> f32 {
    ViewPoint::new(from[0], from[1]).distance_to(ViewPoint::new(to[0], to[1]))
}

/// Runs jellyflow's drag tick in pane pixels at unit zoom to sample velocity for Fret's camera.
/// A square sampling viewport on the longer axis preserves Fret's per-axis edge bands.
pub(crate) fn auto_pan_velocity(pane: Rect, position: GraphPoint, config: AutoPan) -> GraphPoint {
    if config.margin == 0.0 || config.speed == 0.0 {
        return [0.0; 2];
    }
    let local_x = position[0] - pane.x;
    let local_y = position[1] - pane.y;
    let sample = |pointer: ViewPoint, size: ViewSize| {
        let mut controller = CanvasController::default();
        controller.config.auto_pan_band_px = config.margin;
        controller.config.auto_pan_speed_px_per_sec = config.speed;
        let mut view = CanvasView::new();
        let graph = Graph::<(), (), ()>::with_id(GraphId::from_u64(0));
        let _ = controller.on_external_drag_enter(&graph, &view, pointer, None);
        let _ = controller.on_tick(&graph, &mut view, 1.0, size, &GraphPolicy::default(), None);
        [-view.viewport.pan.x, -view.viewport.pan.y]
    };
    let mut velocity = sample(
        ViewPoint::new(local_x, local_y),
        ViewSize::new(pane.width, pane.height),
    );
    let band_x = config.margin.min(pane.width * 0.5);
    let band_y = config.margin.min(pane.height * 0.5);
    if band_x > band_y {
        velocity[0] = sample(
            ViewPoint::new(local_x, pane.width * 0.5),
            ViewSize::new(pane.width, pane.width),
        )[0];
    } else if band_y > band_x {
        velocity[1] = sample(
            ViewPoint::new(pane.height * 0.5, local_y),
            ViewSize::new(pane.height, pane.height),
        )[1];
    }
    velocity
}
