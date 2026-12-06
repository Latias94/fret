//! Read-only `.fret` projections and retained pane bindings.

use fret_base::BaseRuntime;
use fret_core::{NodeId, OccupantId, PathId, UiTree, UiValue, layout::Length};
use fret_data::{
    BlueprintError, DataStore,
    patch::{CustomTagSpec, MountedBlueprint},
    store::StoreId,
};
use fret_render::Rect;

use crate::{RulerLabel, TimelineController, TimelineSelectId, dopesheet::right};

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
    visible_start: PathId,
    visible_end: PathId,
    rows: PathId,
    ruler: PathId,
    playhead: PathId,
    zoom: PathId,
    selection_count: PathId,
    mode: PathId,
    ruler_labels: RulerLabel,
}

impl TimelineMount {
    pub fn new(store: &mut DataStore, namespace: &str, ruler_labels: RulerLabel) -> Self {
        let mut path = |name| store.path(&format!("{namespace}.{name}"));
        Self {
            visible_start: path("visible_start"),
            visible_end: path("visible_end"),
            rows: path("rows"),
            ruler: path("ruler"),
            playhead: path("playhead"),
            zoom: path("zoom"),
            selection_count: path("selection_count"),
            mode: path("mode"),
            ruler_labels,
            store: store.id(),
        }
    }

    /// Publishes only the current row window and bounded ruler ticks. Their positions are
    /// relative to the supplied pane so adjacent labels can reuse the same layout coordinates.
    pub fn publish(
        &self,
        timeline: &TimelineController,
        store: &mut DataStore,
        pane: Rect,
    ) -> bool {
        if store.id() != self.store {
            return false;
        }
        let sheet = timeline.dope_sheet(pane);
        let window = sheet.visible_range();
        let rows: Vec<_> = sheet
            .rows()
            .map(|row| {
                let track = row.track;
                record([
                    ("id", track.id.0.to_string().into()),
                    ("label", track.label.clone().into()),
                    ("top", UiValue::Length(Length::Px(row.bounds.y - pane.y))),
                    ("height", UiValue::Length(Length::Px(track.height))),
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
        let ruler: Vec<_> = timeline
            .time_axis()
            .ruler_ticks(
                f64::from(pane.x)..right(pane),
                timeline.frame_rate(),
                self.ruler_labels,
            )
            .into_iter()
            .map(|tick| {
                record([
                    ("id", tick.frame.to_string().into()),
                    (
                        "x",
                        UiValue::Length(Length::Px((tick.screen_x - f64::from(pane.x)) as f32)),
                    ),
                    ("major", tick.major.into()),
                    ("label", tick.label.into()),
                ])
            })
            .collect();
        let mut changed = false;
        for (path, value) in [
            (self.visible_start, (window.start as f64).into()),
            (self.visible_end, (window.end as f64).into()),
            (self.rows, rows.into()),
            (self.ruler, ruler.into()),
            (self.playhead, timeline.playhead().into()),
            (self.zoom, timeline.time_axis().pixels_per_second().into()),
            (
                self.selection_count,
                (timeline.selection().len() as f64).into(),
            ),
            (self.mode, timeline.mode().as_str().into()),
        ] {
            changed |= store.set(path, value);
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
