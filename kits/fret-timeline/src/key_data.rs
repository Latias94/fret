//! Value data shared by key insertion, duplication, and the hostless clipboard.

use fret_canvas::{CurveKey, CurveKeyId, TangentMode, TangentSide};
use smol_str::SmolStr;

use crate::{TrackId, model::NumericTrack};

#[derive(Debug, Clone, PartialEq)]
pub enum TimelineKeyValue {
    Curve {
        value: f32,
        mode: TangentMode,
        in_tangent: [f64; 2],
        out_tangent: [f64; 2],
        /// Holds the outgoing segment until the next key.
        held: bool,
    },
    Event {
        label: SmolStr,
    },
}

impl TimelineKeyValue {
    pub(crate) fn from_curve(key: &CurveKey, held: bool) -> Self {
        Self::Curve {
            value: key.position[1],
            mode: key.mode,
            in_tangent: key.in_tangent,
            out_tangent: key.out_tangent,
            held,
        }
    }

    pub(crate) fn insert_curve(&self, track: &mut NumericTrack, time: f64) -> Option<CurveKeyId> {
        let Self::Curve {
            value,
            mode,
            in_tangent,
            out_tangent,
            held,
        } = *self
        else {
            return None;
        };
        let curve = &mut track.curve;
        let id = curve.add_key_f64([time, f64::from(value)])?;
        // Canvas also serves direct manipulation callers that want clamping. An authored batch
        // must keep its requested times and values across every channel.
        let key = &curve.keys()[curve.key_index(id)?];
        if key.position_f64() != [time, f64::from(value)] {
            return None;
        }
        if in_tangent != [0.0; 2]
            || out_tangent != [0.0; 2]
            || matches!(mode, TangentMode::Broken | TangentMode::Linked)
        {
            // Install both authored offsets before restoring the mode. Derived modes retain the
            // stored offsets, and Canvas enforces its alignment invariant for linked handles.
            curve.set_tangent_mode(id, TangentMode::Broken);
            if !curve.drag_tangent(id, TangentSide::In, in_tangent)
                || !curve.drag_tangent(id, TangentSide::Out, out_tangent)
            {
                return None;
            }
        }
        curve.set_tangent_mode(id, mode);
        if held {
            track.held.insert(id);
        }
        Some(id)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClipboardKey {
    pub track: TrackId,
    /// Seconds from the earliest copied key, in the shared timeline time space.
    pub time_offset: f64,
    pub value: TimelineKeyValue,
}

/// A portable value payload. Destination keys receive fresh IDs in their target tracks.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TimelineClipboard {
    pub(crate) keys: Vec<ClipboardKey>,
}

impl TimelineClipboard {
    pub fn keys(&self) -> &[ClipboardKey] {
        &self.keys
    }
}
