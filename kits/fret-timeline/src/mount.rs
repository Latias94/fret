//! Read-only `.fret` projections and retained pane bindings.

use std::sync::{Mutex, PoisonError};

use fret_base::BaseRuntime;
use fret_core::{NodeId, OccupantId, PathId, TransactionId, UiTree, UiValue, layout::Length};
use fret_data::{
    BlueprintError, DataStore,
    patch::{CustomTagSpec, MountedBlueprint},
    store::StoreId,
};
use fret_render::Rect;

use crate::{
    RulerLabel, TimeAxisTransform, TimelineController, TimelineSelectId, dopesheet::right,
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
            playhead: path("playhead"),
            zoom: path("zoom"),
            selection_count: path("selection_count"),
            mode: path("mode"),
            ruler_labels,
            store: store.id(),
        }
    }

    /// Publishes only the current row window and bounded ruler ticks. Their positions are
    /// relative to the supplied pane. Ruler offsets are physical distances from its left edge.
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
