//! Read-only `.fret` projections and retained pane bindings.

use std::sync::{Mutex, PoisonError};

use fret_base::BaseRuntime;
use fret_core::{
    EditPhase, NodeId, OccupantId, PathId, TransactionId, UiTree, UiValue, layout::Length,
};
use fret_data::{
    BlueprintError, DataStore,
    patch::{CustomTagSpec, MountedBlueprint},
    store::StoreId,
};
use fret_render::Rect;

use crate::{
    LoopRegion, LoopRegionView, MarkerId, RulerLabel, TimeAxisTransform, TimeRangeBarView,
    TimeRangePart, TimelineController, TimelineSelectId, TransportGesture, TransportTarget,
    dopesheet::right,
};

pub const DOPE_SHEET_TAG: CustomTagSpec =
    CustomTagSpec::new("timeline_dope_sheet", &[]).with_projected_contract("fret-timeline", 1);
pub const CURVE_EDITOR_TAG: CustomTagSpec =
    CustomTagSpec::new("timeline_curve_editor", &[]).with_projected_contract("fret-timeline", 1);
pub const TIMELINE_TAGS: &[CustomTagSpec] = &[DOPE_SHEET_TAG, CURVE_EDITOR_TAG];

/// Pane credentials captured after a successful mount or reconciliation.
#[derive(Debug, Default, Clone, Copy)]
pub struct TimelinePanes {
    pub(crate) dope_sheet: Option<OccupantId>,
    pub(crate) curve_editor: Option<OccupantId>,
}

impl TimelinePanes {
    pub fn bind(
        tree: &UiTree,
        mounted: &MountedBlueprint,
        dope_sheet: Option<NodeId>,
        curve_editor: Option<NodeId>,
    ) -> Self {
        let bind = |node: Option<NodeId>, tag| {
            let node = node?;
            (mounted.tag(node) == Some(tag))
                .then(|| tree.occupant_id(node))
                .flatten()
        };
        Self {
            dope_sheet: bind(dope_sheet, DOPE_SHEET_TAG.tag),
            curve_editor: bind(curve_editor, CURVE_EDITOR_TAG.tag),
        }
    }
}

/// Projects one timeline into host paths. Skins declare matching `extern readonly` values.
/// Seed the externs with [`Self::publish`] before mounting, then refresh after controller updates.
#[derive(Debug)]
pub struct TimelineMount {
    store: StoreId,
    rows: Publication<RowProjection, 3>,
    ruler: Publication<RulerProjection, 1>,
    range_bar: Publication<Option<TimeRangeBarView>, 1>,
    loop_region: Publication<LoopProjection, 1>,
    markers: Publication<MarkerProjection, 1>,
    transport: Publication<Option<TransportGesture>, 1>,
    playhead: PathId,
    zoom: PathId,
    selection_count: PathId,
    mode: PathId,
    ruler_labels: RulerLabel,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct RowProjection {
    revision: TransactionId,
    scroll: f64,
    height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct RulerProjection {
    axis: TimeAxisTransform,
    fps: f64,
    bounds: [f64; 2],
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct LoopProjection {
    region: Option<LoopRegion>,
    visible: Option<LoopRegionView>,
    left: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct MarkerProjection {
    axis: TimeAxisTransform,
    revision: TransactionId,
    bounds: [f64; 2],
    dragging: Option<MarkerId>,
}

#[derive(Debug)]
struct Publication<Key, const N: usize> {
    paths: [PathId; N],
    last: Mutex<Option<Published<Key, N>>>,
}

#[derive(Debug, PartialEq)]
struct Published<Key, const N: usize> {
    key: Key,
    store_revisions: [Option<u64>; N],
}

impl<Key: PartialEq, const N: usize> Publication<Key, N> {
    fn new(paths: [PathId; N]) -> Self {
        Self {
            paths,
            last: Mutex::default(),
        }
    }

    fn publish(
        &self,
        key: Key,
        store: &mut DataStore,
        values: impl FnOnce() -> [UiValue; N],
    ) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let current = Published {
            key,
            store_revisions: self.paths.map(|path| store.revision(path)),
        };
        if last.as_ref() == Some(&current) {
            return false;
        }
        let mut changed = false;
        let mut accepted = true;
        for (path, value) in self.paths.into_iter().zip(values()) {
            if store.get(path) == Some(&value) {
                continue;
            }
            let written = store.set(path, value);
            changed |= written;
            accepted &= written;
        }
        *last = accepted.then(|| Published {
            store_revisions: self.paths.map(|path| store.revision(path)),
            ..current
        });
        changed
    }
}

impl TimelineMount {
    pub fn new(store: &mut DataStore, namespace: &str, ruler_labels: RulerLabel) -> Self {
        let mut path = |name| store.path(&format!("{namespace}.{name}"));
        Self {
            rows: Publication::new([path("visible_start"), path("visible_end"), path("rows")]),
            ruler: Publication::new([path("ruler")]),
            range_bar: Publication::new([path("range_bar")]),
            loop_region: Publication::new([path("loop_region")]),
            markers: Publication::new([path("markers")]),
            transport: Publication::new([path("transport_gesture")]),
            playhead: path("playhead"),
            zoom: path("zoom"),
            selection_count: path("selection_count"),
            mode: path("mode"),
            ruler_labels,
            store: store.id(),
        }
    }

    /// Publishes the row window, ruler ticks, and transport views. Pixel positions are
    /// physical offsets from the supplied pane's left edge.
    pub fn publish(
        &self,
        timeline: &TimelineController,
        store: &mut DataStore,
        pane: Rect,
    ) -> bool {
        if store.id() != self.store {
            return false;
        }
        let row_projection = RowProjection {
            revision: timeline.rows_revision,
            scroll: timeline
                .snapshot()
                .clamp_scroll(timeline.scroll_offset(), f64::from(pane.height)),
            height: pane.height,
        };
        let mut changed = self.rows.publish(row_projection, store, || {
            let sheet = timeline.dope_sheet(Rect::new(0.0, 0.0, pane.width, pane.height));
            let window = sheet.visible_range();
            let rows: Vec<_> = sheet
                .rows()
                .map(|row| {
                    let track = row.track;
                    record([
                        ("id", track.id.0.to_string().into()),
                        ("label", track.label.clone().into()),
                        ("top", Length::Px(row.bounds.y).into()),
                        ("height", Length::Px(track.height).into()),
                        ("group", track.is_group().into()),
                        ("child", track.parent.is_some().into()),
                        ("collapsed", track.collapsed.into()),
                        ("muted", track.muted.into()),
                        ("locked", track.locked.into()),
                        (
                            "selected",
                            timeline
                                .selection()
                                .contains(&TimelineSelectId::Track(track.id))
                                .into(),
                        ),
                    ])
                })
                .collect();
            [
                (window.start as f64).into(),
                (window.end as f64).into(),
                rows.into(),
            ]
        });
        let ruler_projection = RulerProjection {
            axis: *timeline.time_axis(),
            fps: timeline.frame_rate().fps(),
            bounds: [f64::from(pane.x), right(pane)],
        };
        changed |= self.ruler.publish(ruler_projection, store, || {
            let [left, right] = ruler_projection.bounds;
            let ruler: Vec<_> = ruler_projection
                .axis
                .ruler_marks(left..right, timeline.frame_rate())
                .map(|tick| {
                    let label = tick.label(timeline.frame_rate(), self.ruler_labels);
                    record([
                        ("id", tick.frame.to_string().into()),
                        ("x", Length::Px((tick.screen_x - left) as f32).into()),
                        ("major", tick.major.into()),
                        ("label", label.into()),
                    ])
                })
                .collect();
            [ruler.into()]
        });
        for (path, value) in [
            (self.playhead, timeline.playhead().into()),
            (self.zoom, timeline.time_axis().pixels_per_second().into()),
            (
                self.selection_count,
                (timeline.selection().len() as f64).into(),
            ),
        ] {
            if store.get(path) != Some(&value) {
                changed |= store.set(path, value);
            }
        }
        let mode = timeline.mode().as_str();
        if store.get(self.mode).and_then(UiValue::as_str) != Some(mode) {
            changed |= store.set(self.mode, mode.into());
        }
        changed |= self.publish_transport(timeline, store, pane);
        changed
    }

    fn publish_transport(
        &self,
        timeline: &TimelineController,
        store: &mut DataStore,
        pane: Rect,
    ) -> bool {
        let range = timeline.time_range_bar_view(pane);
        let mut changed = self.range_bar.publish(range, store, || {
            [range.map_or(UiValue::Null, |view| {
                record([
                    ("domain_start", view.domain.start().into()),
                    ("domain_end", view.domain.end().into()),
                    ("start", view.window.start().into()),
                    ("end", view.window.end().into()),
                    ("start_fraction", view.fractions[0].into()),
                    ("end_fraction", view.fractions[1].into()),
                ])
            })]
        });
        let left = f64::from(pane.x);
        let loop_projection = LoopProjection {
            region: timeline.snapshot().loop_region(),
            visible: timeline.loop_region_view(pane),
            left,
        };
        changed |= self.loop_region.publish(loop_projection, store, || {
            [loop_projection.region.map_or(UiValue::Null, |region| {
                let (x, handles) = loop_projection
                    .visible
                    .map_or(([0.0; 2], [false; 2]), |view| {
                        (view.screen.map(|x| (x - left) as f32), view.handles)
                    });
                record([
                    ("start", region.start.into()),
                    ("end", region.end.into()),
                    ("enabled", region.enabled.into()),
                    ("visible", loop_projection.visible.is_some().into()),
                    ("start_x", Length::Px(x[0]).into()),
                    ("end_x", Length::Px(x[1]).into()),
                    ("start_handle", handles[0].into()),
                    ("end_handle", handles[1].into()),
                ])
            })]
        });
        let gesture = timeline.transport_gesture();
        let dragging = match gesture {
            Some(TransportGesture {
                target: TransportTarget::Marker(id),
                phase: EditPhase::Begin | EditPhase::Live,
                ..
            }) => Some(id),
            _ => None,
        };
        let markers = MarkerProjection {
            axis: *timeline.time_axis(),
            revision: timeline.snapshot.markers.revision(),
            bounds: [left, right(pane)],
            dragging,
        };
        changed |= self.markers.publish(markers, store, || {
            let markers: Vec<_> = timeline
                .marker_views(pane)
                .map(|view| {
                    record([
                        ("id", view.marker.id.0.to_string().into()),
                        ("label", view.marker.label.clone().into()),
                        ("time", view.marker.time.into()),
                        ("x", Length::Px((view.screen_x - left) as f32).into()),
                        ("dragging", view.dragging.into()),
                    ])
                })
                .collect();
            [markers.into()]
        });
        changed |= self.transport.publish(gesture, store, || {
            [gesture.map_or(UiValue::Null, gesture_record)]
        });
        changed
    }

    /// Publishes timeline state and settles the retained document with the host's Base runtime.
    /// Invalidate the pane's paint when extracting controller-owned geometry into a cached frame.
    pub fn flush(
        &self,
        timeline: &TimelineController,
        pane: Rect,
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
    ) -> Result<(), BlueprintError> {
        self.publish(timeline, store, pane);
        runtime.flush(tree, store, mounted)
    }
}

fn record<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(std::sync::Arc::new(
        fields
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect(),
    ))
}

fn gesture_record(gesture: TransportGesture) -> UiValue {
    let (target, part, marker) = match gesture.target {
        TransportTarget::RangeBar(part) => ("RangeBar", Some(part), None),
        TransportTarget::Loop(part) => ("Loop", part, None),
        TransportTarget::Marker(id) => ("Marker", None, Some(id)),
    };
    let part = part.map_or(UiValue::Null, |part| match part {
        TimeRangePart::Pan => "Pan".into(),
        TimeRangePart::Start => "Start".into(),
        TimeRangePart::End => "End".into(),
    });
    let phase = match gesture.phase {
        EditPhase::Begin => "Begin",
        EditPhase::Live => "Live",
        EditPhase::Commit => "Commit",
        EditPhase::Cancel => "Cancel",
    };
    record([
        ("id", gesture.id.0.to_string().into()),
        ("target", target.into()),
        ("part", part),
        (
            "marker_id",
            marker.map_or(UiValue::Null, |id| id.0.to_string().into()),
        ),
        ("phase", phase.into()),
    ])
}
