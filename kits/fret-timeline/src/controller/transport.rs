//! Range navigation, loop editing, and cue-marker interaction on the shared session.

use std::ops::Range;

use fret_canvas::EditTransaction;
use fret_core::{EditPhase, SeatId, TransactionId, TransactionSink};
use fret_render::Rect;

use crate::{
    LoopRegion, LoopRegionView, MarkerId, TimeAxisTransform, TimeRange, TimeRangeBar,
    TimeRangeBarView, TimeRangePart, TimelineCommandError, TimelineEdit, TimelineError,
    TimelineMarker, TimelineMarkerView, TimelineTransaction, TransportCommit, TransportGesture,
    TransportTarget, dopesheet::right, time_axis::MAX_ZOOM, transport::drag_range,
};

use super::{Gesture, TimelineController};

#[derive(Debug)]
pub(super) enum TransportDrag {
    RangeBar {
        part: TimeRangePart,
        configuration: TimeRangeBar,
        before: TimeAxisTransform,
        window: TimeRange,
        screen: Range<f64>,
        x: f64,
        bar_width: f64,
    },
    Loop {
        before: Option<LoopRegion>,
        playhead: f64,
        grab: Option<(TimeRangePart, TimeGrab)>,
    },
    Marker {
        id: MarkerId,
        before: Option<TimelineMarker>,
        grab: Option<TimeGrab>,
    },
}

impl TransportDrag {
    fn target(&self) -> TransportTarget {
        match self {
            Self::RangeBar { part, .. } => TransportTarget::RangeBar(*part),
            Self::Loop { grab, .. } => TransportTarget::Loop(grab.map(|(part, _)| part)),
            Self::Marker { id, .. } => TransportTarget::Marker(*id),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TimeGrab {
    x: f64,
    zoom: f64,
}

impl TimelineController {
    pub fn set_time_range_bar(&mut self, bar: Option<TimeRangeBar>) -> Result<(), TimelineError> {
        self.ensure_idle()?;
        self.range_bar = bar;
        Ok(())
    }

    pub fn time_range_bar_view(&self, pane: Rect) -> Option<TimeRangeBarView> {
        self.range_bar
            .zip(self.time_axis.visible_time(horizontal_span(pane)?))
            .map(|(bar, range)| bar.project(range))
    }

    /// Starts a range bar drag for the primary seat. See [`Self::begin_range_drag_for_seat`]
    /// for the geometry arguments.
    pub fn begin_range_drag(
        &mut self,
        part: TimeRangePart,
        pane: Rect,
        bar: Range<f64>,
        x: f64,
    ) -> Result<TransportGesture, TimelineError> {
        self.begin_range_drag_for_seat(SeatId::PRIMARY, part, pane, bar, x)
    }

    /// Starts a range bar drag for `seat`. `pane` is the timeline viewport, and `bar` is the
    /// navigator's physical x span. Use [`TimeRangeBarView::hit_test`] to resolve the part.
    pub fn begin_range_drag_for_seat(
        &mut self,
        seat: SeatId,
        part: TimeRangePart,
        pane: Rect,
        bar: Range<f64>,
        x: f64,
    ) -> Result<TransportGesture, TimelineError> {
        self.ensure_idle()?;
        let configuration = self.range_bar.ok_or(TimelineError::Uneditable)?;
        let screen = horizontal_span(pane).ok_or(TimelineError::InvalidPosition)?;
        let visible = self
            .time_axis
            .visible_time(screen.clone())
            .ok_or(TimelineError::InvalidPosition)?;
        let bar_width = bar.end - bar.start;
        if !(bar.start..=bar.end).contains(&x) || !bar_width.is_finite() || bar_width <= 0.0 {
            return Err(TimelineError::InvalidPosition);
        }
        Ok(self.begin_transport(
            seat,
            TransportDrag::RangeBar {
                part,
                configuration,
                before: self.time_axis,
                window: configuration.project(visible).window,
                screen,
                x,
                bar_width,
            },
        ))
    }

    pub fn loop_region_view(&self, pane: Rect) -> Option<LoopRegionView> {
        let region = self.snapshot.loop_region()?;
        let screen = horizontal_span(pane)?;
        let projected = [region.start, region.end].map(|time| self.time_axis.time_to_screen(time));
        if projected[1] < screen.start || projected[0] > screen.end {
            return None;
        }
        Some(LoopRegionView {
            region,
            screen: projected.map(|x| x.clamp(screen.start, screen.end)),
            handles: projected.map(|x| (screen.start..=screen.end).contains(&x)),
        })
    }

    /// Starts a loop region drag for the primary seat.
    pub fn begin_loop_drag(
        &mut self,
        part: TimeRangePart,
        x: f64,
    ) -> Result<TransportGesture, TimelineError> {
        self.begin_loop_drag_for_seat(SeatId::PRIMARY, part, x)
    }

    /// Starts a loop region drag owned by `seat`.
    pub fn begin_loop_drag_for_seat(
        &mut self,
        seat: SeatId,
        part: TimeRangePart,
        x: f64,
    ) -> Result<TransportGesture, TimelineError> {
        self.ensure_idle()?;
        let before = self.snapshot.loop_region.ok_or(TimelineError::Uneditable)?;
        let grab = self.time_grab(x)?;
        Ok(self.begin_transport(
            seat,
            TransportDrag::Loop {
                before: Some(before),
                playhead: self.playhead,
                grab: Some((part, grab)),
            },
        ))
    }

    /// Proposes creating, updating, or clearing a loop region in one Undo step.
    pub fn set_loop_region<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        region: Option<LoopRegion>,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        self.ensure_idle()?;
        if region.is_some_and(|region| region.range().is_none()) {
            return Err(TimelineError::InvalidPosition.into());
        }
        let before = self.snapshot.loop_region;
        if before == region {
            return Ok(None);
        }
        let gesture = self.begin_transport(
            SeatId::PRIMARY,
            TransportDrag::Loop {
                before,
                playhead: self.playhead,
                grab: None,
            },
        );
        self.snapshot.loop_region = region;
        self.clamp_playhead();
        self.commit_transport_edit(gesture, sink)
    }

    /// Visible marker geometry in time order, with IDs breaking ties at the same time.
    pub fn marker_views(&self, pane: Rect) -> impl Iterator<Item = TimelineMarkerView<'_>> {
        let time = horizontal_span(pane).and_then(|screen| self.time_axis.visible_time(screen));
        let dragging = match self.session.baseline() {
            Some((
                _,
                Gesture::Transport(TransportDrag::Marker {
                    id, grab: Some(_), ..
                }),
            )) => Some(*id),
            _ => None,
        };
        time.into_iter().flat_map(move |time| {
            self.snapshot
                .markers_in(time)
                .map(move |marker| TimelineMarkerView {
                    marker,
                    screen_x: self.time_axis.time_to_screen(marker.time),
                    dragging: dragging == Some(marker.id),
                })
        })
    }

    /// Finds the nearest visible cue marker on the marker rail.
    pub fn hit_marker(&self, pane: Rect, x: f64, radius: f64) -> Option<MarkerId> {
        let screen = horizontal_span(pane)?;
        if !(screen.start..=screen.end).contains(&x) || !radius.is_finite() || radius < 0.0 {
            return None;
        }
        let time = self
            .time_axis
            .visible_time((x - radius).max(screen.start)..(x + radius).min(screen.end))?;
        self.snapshot
            .markers_in(time)
            .min_by(|a, b| {
                let distance = |time: f64| (self.time_axis.time_to_screen(time) - x).abs();
                distance(a.time).total_cmp(&distance(b.time))
            })
            .map(|marker| marker.id)
    }

    /// Starts a cue marker drag for the primary seat.
    pub fn begin_marker_drag(
        &mut self,
        id: MarkerId,
        x: f64,
    ) -> Result<TransportGesture, TimelineError> {
        self.begin_marker_drag_for_seat(SeatId::PRIMARY, id, x)
    }

    /// Starts a cue marker drag owned by `seat`.
    pub fn begin_marker_drag_for_seat(
        &mut self,
        seat: SeatId,
        id: MarkerId,
        x: f64,
    ) -> Result<TransportGesture, TimelineError> {
        self.ensure_idle()?;
        let marker = self
            .snapshot
            .marker(id)
            .cloned()
            .ok_or(TimelineError::Uneditable)?;
        let grab = self.time_grab(x)?;
        Ok(self.begin_transport(
            seat,
            TransportDrag::Marker {
                id,
                before: Some(marker),
                grab: Some(grab),
            },
        ))
    }

    /// Proposes a marker creation or an edit to an existing ID's label or time.
    pub fn set_marker<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        marker: TimelineMarker,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        if !marker.time.is_finite() {
            return Err(TimelineError::InvalidMarker(marker.id).into());
        }
        self.edit_marker(marker.id, Some(marker), sink)
    }

    pub fn remove_marker<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        id: MarkerId,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        self.edit_marker(id, None, sink)
    }

    fn edit_marker<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        id: MarkerId,
        after: Option<TimelineMarker>,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        self.ensure_idle()?;
        let before = self.snapshot.marker(id);
        if before == after.as_ref() {
            return Ok(None);
        }
        let gesture = self.begin_transport(
            SeatId::PRIMARY,
            TransportDrag::Marker {
                id,
                before: before.cloned(),
                grab: None,
            },
        );
        self.snapshot.markers.set(id, after);
        self.commit_transport_edit(gesture, sink)
    }

    /// Returns the latest transport gesture phase, including the terminal phase after settlement.
    pub fn transport_gesture(&self) -> Option<TransportGesture> {
        self.transport_gesture
    }

    fn begin_transport(&mut self, seat: SeatId, drag: TransportDrag) -> TransportGesture {
        let target = drag.target();
        let id = self.begin(seat, Gesture::Transport(drag));
        self.publish_transport(target, id, EditPhase::Begin)
    }

    /// Updates from the captured pointer and Begin geometry. Invalid samples keep the prior draft.
    pub fn drag_transport(&mut self, id: TransactionId, x: f64) -> Option<TransportGesture> {
        if self.session.active_tx() != Some(id) || !x.is_finite() {
            return None;
        }
        let (_, Gesture::Transport(drag)) = self.session.baseline()? else {
            return None;
        };
        let target = drag.target();
        match drag {
            TransportDrag::RangeBar {
                part,
                configuration,
                before,
                window,
                screen,
                x: grab,
                bar_width,
            } => {
                if x == *grab {
                    self.time_axis = *before;
                } else {
                    let domain = configuration.domain();
                    let delta = ((x - grab) / bar_width) * domain.duration();
                    let duration = configuration
                        .min_duration()
                        .max((screen.end - screen.start) / MAX_ZOOM);
                    let range = drag_range(*window, *part, delta, duration, Some(domain))?;
                    let mut axis = *before;
                    let updated = if *part == TimeRangePart::Pan
                        && before.visible_time(screen.clone()) == Some(*window)
                    {
                        let offset = (window.start() - range.start()) * before.pixels_per_second();
                        axis.pan_by(offset)
                    } else {
                        axis.fit(range, screen.clone())
                    };
                    if !updated {
                        return None;
                    }
                    self.time_axis = axis;
                }
            }
            TransportDrag::Loop {
                before: Some(before),
                playhead,
                grab: Some((part, grab)),
            } => {
                let anchor = if *part == TimeRangePart::End {
                    before.end
                } else {
                    before.start
                };
                let delta = self.dragged_time(anchor, *grab, x)? - anchor;
                let range = drag_range(before.range()?, *part, delta, 0.0, None)?;
                let region = LoopRegion {
                    start: range.start(),
                    end: range.end(),
                    enabled: before.enabled,
                };
                self.snapshot.loop_region = Some(region);
                self.playhead = region.clamp(*playhead);
            }
            TransportDrag::Marker {
                id,
                before: Some(before),
                grab: Some(grab),
            } => {
                let time = self.dragged_time(before.time, *grab, x)?;
                let mut marker = before.clone();
                marker.time = time;
                self.snapshot.markers.set(*id, Some(marker));
            }
            _ => return None,
        }
        self.session.update_live(id, ());
        Some(self.publish_transport(target, id, EditPhase::Live))
    }

    /// Commits one matching transport gesture. Range-bar gestures update the viewport, and
    /// changed loop or marker gestures submit a single proposal for the host's Undo history.
    pub fn commit_transport<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        id: TransactionId,
        sink: &mut S,
    ) -> Result<Option<TransportCommit<S::Receipt>>, S::Rejection> {
        if !matches!(self.session.baseline(), Some((_, Gesture::Transport(_)))) {
            return Ok(None);
        }
        let Some(((_, Gesture::Transport(drag)), ())) = self.session.commit(id) else {
            return Ok(None);
        };
        let edit = match &drag {
            TransportDrag::Loop { before, .. } => {
                let after = self.snapshot.loop_region;
                (*before != after).then_some(TimelineEdit::EditLoop(EditTransaction {
                    before: *before,
                    after,
                }))
            }
            TransportDrag::Marker { id, before, .. } => {
                let after = self.snapshot.marker(*id);
                (before.as_ref() != after).then(|| TimelineEdit::EditMarker {
                    id: *id,
                    change: EditTransaction {
                        before: before.clone(),
                        after: after.cloned(),
                    },
                })
            }
            TransportDrag::RangeBar { .. } => None,
        };
        let receipt = if let Some(edit) = edit {
            match sink.apply(TimelineTransaction::new(id, edit, Default::default())) {
                Ok(receipt) => Some(receipt),
                Err(rejection) => {
                    self.cancel_transport(id, drag);
                    return Err(rejection);
                }
            }
        } else {
            None
        };
        let gesture = self.publish_transport(drag.target(), id, EditPhase::Commit);
        Ok(Some(TransportCommit { gesture, receipt }))
    }

    fn commit_transport_edit<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        gesture: TransportGesture,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        self.session.update_live(gesture.id, ());
        self.commit_transport(gesture.id, sink)
            .map(|commit| commit.and_then(|commit| commit.receipt))
            .map_err(TimelineCommandError::Rejected)
    }

    pub(super) fn cancel_transport(
        &mut self,
        id: TransactionId,
        drag: TransportDrag,
    ) -> TransportGesture {
        let target = drag.target();
        match drag {
            TransportDrag::RangeBar { before, .. } => self.time_axis = before,
            TransportDrag::Loop {
                before, playhead, ..
            } => {
                self.snapshot.loop_region = before;
                self.playhead = playhead;
            }
            TransportDrag::Marker { id, before, .. } => self.snapshot.markers.set(id, before),
        }
        self.publish_transport(target, id, EditPhase::Cancel)
    }

    fn publish_transport(
        &mut self,
        target: TransportTarget,
        id: TransactionId,
        phase: EditPhase,
    ) -> TransportGesture {
        let gesture = TransportGesture { target, id, phase };
        self.transport_gesture = Some(gesture);
        gesture
    }

    fn time_grab(&self, x: f64) -> Result<TimeGrab, TimelineError> {
        if !x.is_finite() {
            return Err(TimelineError::InvalidPosition);
        }
        Ok(TimeGrab {
            x,
            zoom: self.time_axis.pixels_per_second(),
        })
    }

    fn dragged_time(&self, anchor: f64, grab: TimeGrab, x: f64) -> Option<f64> {
        let time = if x == grab.x {
            anchor
        } else {
            self.snap
                .snap(anchor + (x - grab.x) / grab.zoom, self.frame_rate)
        };
        time.is_finite().then_some(time)
    }

    pub(super) fn has_playhead_capture(&self) -> bool {
        matches!(
            self.session.baseline(),
            Some((
                _,
                Gesture::Scrub { .. } | Gesture::Transport(TransportDrag::Loop { .. })
            ))
        )
    }

    pub(super) fn clamp_to_loop(&self, time: f64) -> f64 {
        self.snapshot
            .loop_region()
            .map_or(time, |region| region.clamp(time))
    }

    pub(super) fn clamp_playhead(&mut self) {
        self.playhead = self.clamp_to_loop(self.playhead);
    }
}

fn horizontal_span(pane: Rect) -> Option<Range<f64>> {
    let (left, right) = (f64::from(pane.x), right(pane));
    (left.is_finite() && right.is_finite() && left < right).then_some(left..right)
}
