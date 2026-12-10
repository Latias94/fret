//! Virtualized rows, key picking, and rectangular selection in surface coordinates.

use std::ops::Range;

use fret_canvas::{SelectionMatch, SelectionRect};
use fret_render::Rect;

use crate::{TimeAxisTransform, TimelineController, TimelineSelectId, TimelineTrack};

#[derive(Debug, Clone, Copy)]
pub struct TrackRow<'a> {
    /// Index in the expanded track order, independent of recycling and scroll.
    pub index: usize,
    pub track: &'a TimelineTrack,
    pub bounds: Rect,
}

impl TrackRow<'_> {
    pub fn key_y(self) -> f32 {
        self.bounds.y + self.bounds.height * 0.5
    }
}

#[derive(Debug)]
pub struct DopeSheet<'a> {
    timeline: &'a TimelineController,
    bounds: Rect,
}

impl<'a> DopeSheet<'a> {
    pub(crate) fn new(timeline: &'a TimelineController, bounds: Rect) -> Self {
        Self { timeline, bounds }
    }

    pub fn time_axis(&self) -> &'a TimeAxisTransform {
        self.timeline.time_axis()
    }

    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    pub fn visible_range(&self) -> Range<usize> {
        self.timeline
            .snapshot
            .row_range(self.timeline.scroll_offset(), self.height())
    }

    /// One prefix lookup followed by constant work per yielded row. The iterator borrows all
    /// track contents and needs no per-row allocations.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = TrackRow<'a>> + 'a {
        let snapshot = self.timeline.snapshot();
        let plan = snapshot.row_plan(self.timeline.scroll_offset(), self.height());
        let mut offset = snapshot.axis.prefix(plan.visible.start) - plan.scroll_offset;
        let bounds = self.bounds;
        plan.visible.map(move |index| {
            let track = &snapshot.tracks[snapshot.rows[index]];
            let y = f64::from(bounds.y) + offset;
            offset += f64::from(track.height);
            TrackRow {
                index,
                track,
                bounds: Rect::new(bounds.x, y as f32, bounds.width, track.height),
            }
        })
    }

    /// Returns the nearest key marker inside `radius`, or the containing track row.
    pub fn hit_test(&self, point: [f32; 2], radius: f32) -> Option<TimelineSelectId> {
        if !contains(self.bounds, point) || !radius.is_finite() || radius < 0.0 {
            return None;
        }
        let snapshot = self.timeline.snapshot();
        let scroll = snapshot.clamp_scroll(self.timeline.scroll_offset(), self.height());
        let content_y = scroll + f64::from(point[1]) - f64::from(self.bounds.y);
        let containing = snapshot.axis.lookup(content_y);
        let track = &snapshot.tracks[*snapshot.rows.get(containing)?];
        let radius = f64::from(radius);
        let visible = self.visible_range();
        let start = visible.start.max(snapshot.axis.lookup(content_y - radius));
        let end = visible
            .end
            .min(snapshot.axis.lookup(content_y + radius) + 1);
        let axis = self.time_axis();
        let [x, y] = point.map(f64::from);
        let mut nearest = None;
        for index in start..end {
            let track = &snapshot.tracks[snapshot.rows[index]];
            let top = (f64::from(self.bounds.y) + (snapshot.axis.prefix(index) - scroll)) as f32;
            let dy = (y - f64::from(top + track.height * 0.5)).abs();
            if dy > radius {
                continue;
            }
            let dx = ((radius - dy) * (radius + dy)).sqrt();
            let start = (x - dx).max(f64::from(self.bounds.x));
            let end = (x + dx).min(right(self.bounds));
            if let Some(range) = axis.visible_time(start..end) {
                for key in track.keys_in(range) {
                    let distance = (axis.time_to_screen(key.time_secs) - x).hypot(dy);
                    if distance <= radius && nearest.is_none_or(|(best, _)| distance < best) {
                        nearest = Some((distance, TimelineSelectId::Key(track.id, key.id)));
                    }
                }
            }
        }
        Some(nearest.map_or(TimelineSelectId::Track(track.id), |(_, key)| key))
    }

    /// Selects visible key centers. Crossing the pane's left edge also selects each row
    /// with a center in the marquee and no enclosed keys.
    pub fn marquee(&self, bounds: Rect) -> Option<Vec<TimelineSelectId>> {
        let marquee = SelectionRect::new(bounds, SelectionMatch::Contains)?;
        let left = f64::from(bounds.x.max(self.bounds.x));
        let right = right(bounds).min(right(self.bounds));
        let top = bounds.y.max(self.bounds.y);
        let bottom = bottom(bounds).min(bottom(self.bounds).next_down());
        let axis = self.time_axis();
        let mut selected = Vec::new();
        if let Some(time) = axis.visible_time(left..right) {
            for row in self.rows() {
                let y = row.key_y();
                if y < top || f64::from(y) > bottom {
                    continue;
                }
                let start = selected.len();
                selected.extend(row.track.keys_in(time).filter_map(|key| {
                    let x = axis.time_to_screen(key.time_secs) as f32;
                    marquee
                        .matches_rect(Rect::new(x, y, 0.0, 0.0))
                        .then_some(TimelineSelectId::Key(row.track.id, key.id))
                }));
                if selected.len() == start
                    && marquee.matches_rect(Rect::new(self.bounds.x, y, 0.0, 0.0))
                {
                    selected.push(TimelineSelectId::Track(row.track.id));
                }
            }
        }
        Some(selected)
    }

    fn height(&self) -> f64 {
        f64::from(self.bounds.height.max(0.0))
    }
}

pub(crate) fn right(bounds: Rect) -> f64 {
    f64::from(bounds.x) + f64::from(bounds.width)
}

pub(crate) fn bottom(bounds: Rect) -> f64 {
    f64::from(bounds.y) + f64::from(bounds.height)
}

pub(crate) fn contains(bounds: Rect, [x, y]: [f32; 2]) -> bool {
    bounds.x <= x && f64::from(x) < right(bounds) && bounds.y <= y && f64::from(y) < bottom(bounds)
}
