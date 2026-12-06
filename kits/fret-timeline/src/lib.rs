//! Hostless timeline editing with a shared DopeSheet and CurveEditor model.

#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

mod controller;
mod curve_editor;
mod dopesheet;
mod model;
mod mount;
mod render;
mod time_axis;
mod transaction;

pub use controller::{ScaleHandle, ScrubEvent, TimelineCancel, TimelineController, TimelineMode};
pub use curve_editor::{
    CurveEditor, CurveSegment, CurveTangentMode, TangentHandle, ValueAxisTransform,
};
pub use dopesheet::{DopeSheet, TrackRow};
pub use model::{
    EventKey, KeyId, Keyframe, TimelineError, TimelineSelectId, TimelineSnapshot, TimelineTrack,
    TrackId,
};
pub use time_axis::{
    FrameRate, MAX_RULER_TICKS, RulerLabel, RulerTick, TimeAxisTransform, TimeRange, TimeSnapMode,
};
pub use transaction::{TimelineChange, TimelineDirection, TimelineTransaction};

pub use mount::{CURVE_EDITOR_TAG, DOPE_SHEET_TAG, TIMELINE_TAGS, TimelineMount, TimelinePanes};
pub use render::{TimelineOverlay, TimelineRenderer, TimelineStyle};
