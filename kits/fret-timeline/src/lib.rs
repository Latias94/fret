//! Hostless timeline editing with a shared DopeSheet and CurveEditor model.

#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

mod controller;
mod curve_editor;
mod dopesheet;
mod key_data;
mod model;
mod mount;
mod render;
mod time_axis;
mod transaction;
mod transport;

pub use controller::{
    ScaleHandle, ScrubEvent, TimelineCancel, TimelineController, TimelineKeyInput,
    TimelineKeyOutcome, TimelineMode, TimelinePane,
};
pub use curve_editor::{
    CurveEditor, CurveSegment, CurveTangentMode, TangentHandle, ValueAxisTransform, ValueSnapMode,
};
pub use dopesheet::{DopeSheet, TrackRow};
pub use key_data::{ClipboardKey, TimelineClipboard, TimelineKeyValue};
pub use model::{
    EventKey, KeyId, Keyframe, TimelineError, TimelineSelectId, TimelineSnapshot, TimelineTrack,
    TrackId,
};
pub use time_axis::{
    FrameRate, MAX_RULER_TICKS, RulerLabel, RulerTick, TimeAxisTransform, TimeRange, TimeSnapMode,
};
pub use transaction::{
    TimelineChange, TimelineCommandError, TimelineDirection, TimelineEdit, TimelineTransaction,
};
pub use transport::{
    LoopRegion, LoopRegionView, MarkerId, TimeRangeBar, TimeRangeBarView, TimeRangePart,
    TimelineMarker, TimelineMarkerView, TransportCommit, TransportGesture, TransportTarget,
};

pub use mount::{CURVE_EDITOR_TAG, DOPE_SHEET_TAG, TIMELINE_TAGS, TimelineMount, TimelinePanes};
pub use render::{TimelineOverlay, TimelineRenderer, TimelineStyle};
