use fret_canvas::{BezierCurve, CurveKeyId};
use fret_core::{EditPhase, KeyCode, Modifiers, SeatId, TransactionId, TransactionSink};
use fret_render::{DrawList, Rect};
use fret_timeline::{
    EventKey, FrameRate, KeyId, ScaleHandle, TimeSnapMode, TimelineCancel, TimelineController,
    TimelineDirection, TimelineError, TimelineKeyInput, TimelineKeyOutcome, TimelineMode,
    TimelinePane, TimelineRenderer, TimelineSelectId, TimelineSnapshot, TimelineTrack,
    TimelineTransaction, TrackId, ValueSnapMode,
};

const DOPE_PANE: Rect = Rect::new(0.0, 0.0, 640.0, 140.0);
const CURVE_PANE: Rect = Rect::new(0.0, 140.0, 640.0, 160.0);
const GROUP_ID: TrackId = TrackId(1);
const NUMERIC_ID: TrackId = TrackId(2);
const LOCKED_ID: TrackId = TrackId(3);
const EVENTS_ID: TrackId = TrackId(4);

#[derive(Debug)]
struct TimelineDoc {
    snapshot: TimelineSnapshot,
    reject: bool,
    applied: Vec<TimelineTransaction>,
}

impl TransactionSink<TimelineTransaction> for TimelineDoc {
    type Receipt = TransactionId;
    type Rejection = &'static str;

    fn apply(&mut self, batch: TimelineTransaction) -> Result<Self::Receipt, Self::Rejection> {
        if self.reject {
            return Err("veto");
        }
        self.snapshot
            .apply_transaction(&batch, TimelineDirection::Forward)
            .map_err(|_| "conflict")?;
        let id = batch.id;
        self.applied.push(batch);
        Ok(id)
    }
}

fn make_snapshot() -> (TimelineSnapshot, [CurveKeyId; 3], CurveKeyId) {
    let mut curve = BezierCurve::new(-2.0..=16.0, -10.0..=10.0).unwrap();
    let keys = [[0.5, 0.0], [2.0, 2.5], [4.5, -1.5]].map(|pt| curve.add_key(pt).unwrap());

    let mut locked_curve = BezierCurve::new(-2.0..=16.0, -10.0..=10.0).unwrap();
    let locked_key = locked_curve.add_key([1.0, 1.0]).unwrap();

    let group = TimelineTrack::group(GROUP_ID, "Transform");
    let mut numeric = TimelineTrack::numeric(NUMERIC_ID, "Translate X", curve);
    numeric.parent = Some(GROUP_ID);
    let mut locked = TimelineTrack::numeric(LOCKED_ID, "Locked Y", locked_curve);
    locked.parent = Some(GROUP_ID);
    locked.locked = true;
    let mut events = TimelineTrack::events(
        EVENTS_ID,
        "Footsteps",
        vec![
            EventKey {
                id: 10,
                time_secs: 1.0,
                label: "StepL".into(),
            },
            EventKey {
                id: 11,
                time_secs: 3.0,
                label: "StepR".into(),
            },
        ],
    )
    .unwrap();
    events.muted = true;

    let snapshot = TimelineSnapshot::new(vec![group, numeric, locked, events]).unwrap();
    (snapshot, keys, locked_key)
}

/// Fuzzes `fret-timeline` across multi-seat playhead scrubs + Escape cancellation,
/// DopeSheet & CurveEditor key drags + scale handles + veto rollback + Undo/Redo roundtrips,
/// locked-track rejection, group collapse/expand, extreme scroll/zoom, and renderer output.
pub(super) fn fuzz_timeline(stream: &[u8]) {
    let (initial, keys, locked_key) = make_snapshot();
    let (doc_snapshot, _, _) = make_snapshot();
    let mut doc = TimelineDoc {
        snapshot: doc_snapshot,
        reject: false,
        applied: Vec::new(),
    };
    let mut timeline = TimelineController::new(initial);
    assert!(timeline.set_track_viewport_height(f64::from(DOPE_PANE.height)));
    assert!(!timeline.set_track_viewport_height(f64::NAN));
    assert!(!timeline.set_track_viewport_height(-10.0));
    assert!(!timeline.set_scroll_offset(f64::NAN));

    let seats = [SeatId::PRIMARY, SeatId(1), SeatId(2)];
    let mut revision = 1u64;

    for chunk in stream.chunks(4).take(24) {
        let op = chunk[0] % 9;
        let a = chunk.get(1).copied().unwrap_or(0);
        let b = chunk.get(2).copied().unwrap_or(0);
        let c = chunk.get(3).copied().unwrap_or(0);
        let seat = seats[usize::from(c) % seats.len()];
        let other = seats[(usize::from(c) + 1) % seats.len()];
        doc.reject = (c & 4) != 0;

        match op {
            0 => {
                // Multi-seat playhead scrub: wrong-seat Escape ignored, owner Escape restores exact playhead.
                let before = timeline.playhead();
                let start_x = 40.0 + f64::from(a) * 2.0;
                let drag_x = 40.0 + f64::from(b) * 2.0;
                if let Ok(begin) = timeline.begin_scrub_for_seat(seat, start_x) {
                    assert_eq!(begin.phase, EditPhase::Begin);
                    let _ = timeline.scrub_to(begin.id, drag_x);
                    // Another seat's Escape must not hijack the scrub.
                    assert_eq!(
                        timeline
                            .handle_key(
                                TimelineKeyInput {
                                    key: &KeyCode::Escape,
                                    modifiers: Modifiers::default(),
                                    seat: other,
                                    pane: TimelinePane::DopeSheet,
                                    bounds: DOPE_PANE,
                                },
                                &mut doc,
                            )
                            .unwrap(),
                        TimelineKeyOutcome::Ignored
                    );
                    if a & 1 == 0 {
                        let outcome = timeline
                            .handle_key(
                                TimelineKeyInput {
                                    key: &KeyCode::Escape,
                                    modifiers: Modifiers::default(),
                                    seat,
                                    pane: TimelinePane::DopeSheet,
                                    bounds: DOPE_PANE,
                                },
                                &mut doc,
                            )
                            .unwrap();
                        assert!(matches!(
                            outcome,
                            TimelineKeyOutcome::Cancelled(TimelineCancel::Scrub(_))
                        ));
                        assert!((timeline.playhead() - before).abs() < 1e-9);
                    } else {
                        let committed = timeline.commit_scrub(begin.id).unwrap();
                        assert_eq!(committed.phase, EditPhase::Commit);
                        assert!(timeline.playhead().is_finite());
                    }
                }
            }
            1 => {
                // Keyframe drag in DopeSheet or CurveEditor with seat-scoped Escape or commit.
                let key = keys[usize::from(a) % keys.len()];
                let target = TimelineSelectId::Key(NUMERIC_ID, KeyId::Curve(key));
                let grab = [100.0 + f64::from(a % 64), 180.0];
                let drag = [
                    grab[0] + f64::from(b as i8) * 0.5,
                    grab[1] + f64::from(c as i8) * 0.25,
                ];
                let pane = if a & 1 == 0 {
                    TimelinePane::DopeSheet
                } else {
                    TimelinePane::CurveEditor
                };
                let started = match pane {
                    TimelinePane::DopeSheet => {
                        timeline.begin_key_drag_for_seat(seat, target, grab[0])
                    }
                    TimelinePane::CurveEditor => {
                        timeline.begin_curve_key_drag_for_seat(seat, target, grab, CURVE_PANE)
                    }
                };
                if let Ok(tx) = started {
                    let _ = timeline.drag_keys(tx, drag);
                    if b & 1 == 0 {
                        let _ = timeline.cancel(tx);
                    } else {
                        let _ = timeline.commit_edit(tx, &mut doc);
                    }
                    assert_eq!(timeline.active_transaction(), None);
                }
            }
            2 => {
                // Locked track must always reject edits with TimelineError::Uneditable.
                let target = TimelineSelectId::Key(LOCKED_ID, KeyId::Curve(locked_key));
                assert_eq!(
                    timeline.begin_key_drag_for_seat(seat, target, 100.0),
                    Err(TimelineError::Uneditable)
                );
            }
            3 => {
                // Toggle mode, frame rate, snap modes, and collapse/expand group track.
                timeline.set_mode(match a % 3 {
                    0 => TimelineMode::DopeSheet,
                    1 => TimelineMode::CurveEditor,
                    _ => TimelineMode::Split,
                });
                timeline.set_frame_rate(match b % 3 {
                    0 => FrameRate::Fps24,
                    1 => FrameRate::Fps30,
                    _ => FrameRate::Fps60,
                });
                timeline.set_snap_mode(if c & 1 == 0 {
                    TimeSnapMode::None
                } else {
                    TimeSnapMode::WholeFrames
                });
                timeline.set_value_snap_mode(if c & 2 == 0 {
                    ValueSnapMode::None
                } else {
                    ValueSnapMode::Step(0.5)
                });
                let _ = timeline.set_track_collapsed(GROUP_ID, (a & 4) != 0);
            }
            4 => {
                // Marquee selection + scale handle drag (if selection non-empty).
                let rect = Rect::new(
                    f32::from(a % 120),
                    f32::from(b % 40),
                    f32::from(c % 160) + 20.0,
                    80.0,
                );
                timeline.select_marquee(
                    seat,
                    TimelinePane::DopeSheet,
                    DOPE_PANE,
                    rect,
                    Modifiers {
                        shift: a & 1 != 0,
                        ..Modifiers::default()
                    },
                );
                let handle = if b & 1 == 0 {
                    ScaleHandle::Start
                } else {
                    ScaleHandle::End
                };
                if let Ok(tx) = timeline.begin_key_scale_for_seat(seat, handle, 120.0) {
                    let _ = timeline.drag_keys(tx, [120.0 + f64::from(c as i8), 0.0]);
                    let _ = timeline.cancel(tx);
                    assert_eq!(timeline.active_transaction(), None);
                }
            }
            5 => {
                // Zoom & scroll including extreme bounds.
                let time_factor = 0.5 + f64::from(a % 4) * 0.5;
                let value_factor = 0.5 + f64::from(b % 4) * 0.5;
                let _ =
                    timeline.zoom_curve_at(CURVE_PANE, [200.0, 200.0], [time_factor, value_factor]);
                let scroll = match c % 4 {
                    0 => 0.0,
                    1 => f64::MAX,
                    2 => -50.0,
                    _ => f64::from(a) * 12.0,
                };
                assert!(timeline.set_scroll_offset(scroll));
                assert!(timeline.scroll_offset().is_finite() && timeline.scroll_offset() >= 0.0);
            }
            6 => {
                // Sync fresh authoritative snapshot (and verify duplicate revision is rejected).
                revision += 1;
                let (fresh_a, _, _) = make_snapshot();
                let (fresh_b, _, _) = make_snapshot();
                assert!(
                    timeline
                        .sync_authoritative_snapshot(revision, fresh_a)
                        .unwrap()
                );
                assert!(
                    !timeline
                        .sync_authoritative_snapshot(revision, fresh_b)
                        .unwrap()
                );
                // Re-sync authoritative document history to match the freshly installed baseline.
                let (reset_doc, _, _) = make_snapshot();
                doc.snapshot = reset_doc;
                doc.applied.clear();
            }
            7 => {
                // Exercise DopeSheet & CurveEditor hit testing & TimelineRenderer output.
                let sheet = timeline.dope_sheet(DOPE_PANE);
                let _ = sheet.hit_test([f32::from(a) * 2.0, f32::from(b)], 6.0);
                let curve_ed = timeline.curve_editor(CURVE_PANE, f64::from(DOPE_PANE.height));
                let _ = curve_ed.hit_key([f32::from(a) * 2.0, 140.0 + f32::from(b % 140)], 6.0);
                let mut renderer = TimelineRenderer::default();
                let mut out = DrawList::new();
                renderer.paint_dope_sheet(&timeline, DOPE_PANE, 1.0, &mut out);
            }
            _ => {
                // Undo the latest committed transaction on the authoritative doc.
                if let Some(last) = doc.applied.pop() {
                    doc.snapshot
                        .apply_transaction(&last, TimelineDirection::Reverse)
                        .unwrap();
                }
            }
        }
    }

    assert_eq!(timeline.active_transaction(), None);
    assert!(timeline.playhead().is_finite());
    assert!(timeline.scroll_offset().is_finite() && timeline.scroll_offset() >= 0.0);
}
