use fret_canvas::{BezierCurve, CurveKeyId, TangentMode, TangentSide};
use fret_core::{
    EditPhase, KeyCode, Modifiers, NavDirection, SeatId, TransactionId, TransactionSink,
};
use fret_render::Rect;
use fret_timeline::{
    CurveSegment, CurveTangentMode, EventKey, FrameRate, KeyId, ScaleHandle, TimeAxisTransform,
    TimeSnapMode, TimelineCancel, TimelineCommandError, TimelineController, TimelineDirection,
    TimelineEdit, TimelineError, TimelineKeyInput, TimelineKeyOutcome, TimelineMode, TimelinePane,
    TimelineSelectId, TimelineSnapshot, TimelineTrack, TimelineTransaction, TrackId,
    ValueAxisTransform, ValueSnapMode,
};

const PANE: Rect = Rect::new(0.0, 0.0, 800.0, 120.0);
const CURVES: Rect = Rect::new(0.0, 120.0, 800.0, 160.0);
const NUMERIC: TrackId = TrackId(1);
const EVENTS: TrackId = TrackId(2);
const SECONDARY: SeatId = SeatId(1);

fn event(id: u64, time_secs: f64) -> EventKey {
    EventKey {
        id,
        time_secs,
        label: "Cue".into(),
    }
}

fn snapshot() -> (TimelineSnapshot, [CurveKeyId; 3]) {
    snapshot_with_locks(false, false)
}

fn snapshot_with_locks(
    numeric_locked: bool,
    event_locked: bool,
) -> (TimelineSnapshot, [CurveKeyId; 3]) {
    let mut curve = BezierCurve::new(-2.0..=8.0, -4.0..=4.0).unwrap();
    let ids = [[1.0, 0.0], [2.0, 1.0], [4.0, -1.0]].map(|point| curve.add_key(point).unwrap());
    let mut tracks = vec![
        TimelineTrack::numeric(NUMERIC, "Position", curve),
        TimelineTrack::events(EVENTS, "Sound", vec![event(8, 1.5), event(9, 3.0)]).unwrap(),
    ];
    tracks[0].locked = numeric_locked;
    tracks[1].locked = event_locked;
    (TimelineSnapshot::new(tracks).unwrap(), ids)
}

#[derive(Debug)]
struct Document {
    snapshot: TimelineSnapshot,
    attempts: usize,
    undo: Vec<TimelineTransaction>,
    reject: bool,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            snapshot: snapshot().0,
            attempts: 0,
            undo: Vec::new(),
            reject: false,
        }
    }
}

impl TransactionSink<TimelineTransaction> for Document {
    type Receipt = TransactionId;
    type Rejection = &'static str;

    fn apply(&mut self, batch: TimelineTransaction) -> Result<Self::Receipt, Self::Rejection> {
        self.attempts += 1;
        if self.reject {
            return Err("rejected");
        }
        self.snapshot
            .apply_transaction(&batch, TimelineDirection::Forward)
            .map_err(|error| match error {
                TimelineError::Uneditable => "uneditable",
                _ => "conflict",
            })?;
        let id = batch.id;
        self.undo.push(batch);
        Ok(id)
    }
}

fn escape(timeline: &mut TimelineController, seat: SeatId) -> TimelineKeyOutcome<TransactionId> {
    timeline
        .handle_key(
            TimelineKeyInput {
                key: &KeyCode::Escape,
                modifiers: Modifiers::default(),
                seat,
                pane: TimelinePane::DopeSheet,
                bounds: PANE,
            },
            &mut Document::default(),
        )
        .unwrap()
}

fn position(model: &TimelineSnapshot, track: TrackId, key: impl Into<KeyId>) -> [f64; 2] {
    model
        .track(track)
        .unwrap()
        .key_position(key.into())
        .unwrap()
}

#[test]
fn accepted_commit_revision_supersedes_a_busy_snapshot_retry() {
    struct VersionedDocument {
        host: Document,
        revision: u64,
    }

    impl TransactionSink<TimelineTransaction> for VersionedDocument {
        type Receipt = u64;
        type Rejection = &'static str;

        fn apply(&mut self, batch: TimelineTransaction) -> Result<u64, Self::Rejection> {
            self.host.apply(batch)?;
            self.revision += 1;
            Ok(self.revision)
        }
    }

    let (initial, [key, ..]) = snapshot();
    let mut timeline = TimelineController::new(initial);
    assert_eq!(
        timeline.sync_authoritative_snapshot(10, snapshot().0),
        Ok(true)
    );
    let drag = timeline
        .begin_key_drag(TimelineSelectId::Key(NUMERIC, key.into()), 100.0)
        .unwrap();
    assert!(timeline.drag_keys(drag, [150.0, 0.0]));
    assert_eq!(
        timeline.sync_authoritative_snapshot(11, snapshot().0),
        Err(TimelineError::Busy)
    );
    let mut document = VersionedDocument {
        host: Document::default(),
        revision: 11,
    };
    assert_eq!(
        timeline.commit_edit_with_revision(drag, &mut document, |revision| *revision),
        Ok(Some(12))
    );
    assert_eq!(
        timeline.sync_authoritative_snapshot(11, snapshot().0),
        Ok(false)
    );
    assert_eq!(position(timeline.snapshot(), NUMERIC, key), [1.5, 0.0]);
    assert_eq!(
        timeline.sync_authoritative_snapshot(12, document.host.snapshot),
        Ok(true)
    );
    assert_eq!(
        timeline.sync_authoritative_snapshot(12, snapshot().0),
        Ok(false)
    );
    assert_eq!(position(timeline.snapshot(), NUMERIC, key), [1.5, 0.0]);
}

#[test]
fn curve_key_picking_requires_the_center_inside_all_four_pane_edges() {
    let pane = Rect::new(100.0, 120.0, 200.0, 160.0);
    for (key_center, press, expected) in [
        ([99.0, 200.0], [101.0, 200.0], false),
        ([301.0, 200.0], [299.0, 200.0], false),
        ([200.0, 119.0], [200.0, 121.0], false),
        ([200.0, 281.0], [200.0, 279.0], false),
        ([100.0, 200.0], [101.0, 200.0], true),
        ([300.0, 200.0], [299.0, 200.0], false),
        ([200.0, 120.0], [200.0, 121.0], true),
        ([200.0, 280.0], [200.0, 279.0], false),
        ([200.0, 200.0], [200.0, 200.0], true),
    ] {
        let mut curve = BezierCurve::new(0.0..=4.0, -4.0..=4.0).unwrap();
        let key = curve
            .add_key([key_center[0] / 100.0, (200.0 - key_center[1]) / 32.0])
            .unwrap();
        let snapshot =
            TimelineSnapshot::new(vec![TimelineTrack::numeric(NUMERIC, "Position", curve)])
                .unwrap();
        let timeline = TimelineController::new(snapshot);
        let editor = timeline.curve_editor(pane, 120.0);
        assert_eq!(
            editor.hit_key(press, 3.0),
            expected.then_some(TimelineSelectId::Key(NUMERIC, key.into())),
            "center: {key_center:?}"
        );
    }
}

#[test]
fn dope_sheet_picks_a_key_across_a_row_boundary() {
    let (snapshot, _) = snapshot();
    let timeline = TimelineController::new(snapshot);
    let sheet = timeline.dope_sheet(PANE);
    let mut rows = sheet.rows();
    let first = rows.next().unwrap();
    let second = rows.next().unwrap();
    let point = [150.0, second.bounds.y - 1.0];
    let dy = second.key_y() - point[1];
    assert!(point[1] > first.key_y());
    assert_eq!(
        sheet.hit_test(point, dy - 1.0),
        Some(TimelineSelectId::Track(NUMERIC))
    );
    assert_eq!(
        sheet.hit_test(point, dy),
        Some(TimelineSelectId::Key(EVENTS, KeyId::Event(8)))
    );
}

#[test]
fn curve_editor_ignores_fully_clipped_tangents_but_picks_visible_slivers() {
    let (snapshot, [_, key, _]) = snapshot();
    let mut timeline = TimelineController::new(snapshot);
    timeline.select(
        SeatId::PRIMARY,
        TimelineSelectId::Key(NUMERIC, key.into()),
        Modifiers::default(),
    );
    let editor = timeline.curve_editor(CURVES, 120.0);
    let handle = editor
        .tangent_handle(NUMERIC, key, TangentSide::Out)
        .unwrap();
    let [x, y] = editor
        .data_to_screen(handle.point)
        .map(|point| point as f32);
    for (clipped, expected) in [(4.0, None), (1.0, Some(handle))] {
        let pane = Rect::new(CURVES.x, CURVES.y, x - clipped, CURVES.height);
        assert_eq!(
            timeline
                .curve_editor(pane, 120.0)
                .hit_tangent([x - clipped - 0.5, y], 6.0),
            expected
        );
    }
}

#[test]
fn virtual_rows_seek_into_ten_thousand_tracks_with_constant_work_per_row() {
    let heights = [21.0_f32, 35.0, 19.0, 29.0];
    let tracks = (0..10_000)
        .map(|i| {
            let mut track =
                TimelineTrack::events(TrackId(i as u64), "Event track", vec![event(1, 2.0)])
                    .unwrap();
            track.height = heights[i % heights.len()];
            track
        })
        .collect();
    let mut timeline = TimelineController::new(TimelineSnapshot::new(tracks).unwrap());
    let pane = Rect::new(60.0, 50.0, 400.0, 65.0);
    let start = 8_000;
    let (visits, allocations) = fret_test::measure_allocations(|| {
        let mut visits = 0;
        for index in start..start + 15 {
            let offset = (index / 4) as f64 * 104.0
                + heights[..index % 4]
                    .iter()
                    .map(|&x| f64::from(x))
                    .sum::<f64>();
            assert!(timeline.set_scroll_offset(offset + 6.0));
            let sheet = timeline.dope_sheet(pane);
            let rows = sheet.rows();
            assert_eq!(sheet.visible_range().start, index);
            assert!(rows.len() <= 5);
            for (i, row) in rows.enumerate() {
                visits += 1;
                assert_eq!(row.track.id, TrackId((index + i) as u64));
                if row.key_y() < pane.y + pane.height {
                    assert_eq!(
                        sheet.hit_test([200.0, row.key_y()], 5.0),
                        Some(TimelineSelectId::Key(row.track.id, KeyId::Event(1)))
                    );
                    assert_eq!(
                        sheet.hit_test([90.0, row.key_y()], 3.0),
                        Some(TimelineSelectId::Track(row.track.id))
                    );
                }
                if i == 0 {
                    assert_eq!(row.bounds.y, 44.0);
                }
            }
        }
        visits
    });
    assert!(visits <= 15 * 5);
    assert_eq!(allocations, 0);
    timeline.set_scroll_offset(f64::MAX);
    let tail = timeline.dope_sheet(pane).visible_range();
    assert_eq!(tail.end, 10_000);
    assert!(tail.len() <= 5);
}

#[test]
fn scrolling_up_from_the_canonical_tail_moves_the_rows_immediately() {
    let tracks = (0..10_000)
        .map(|id| TimelineTrack::group(TrackId(id), "Track"))
        .collect();
    let mut timeline = TimelineController::new(TimelineSnapshot::new(tracks).unwrap());
    assert!(timeline.set_track_viewport_height(f64::from(PANE.height)));
    assert!(timeline.set_scroll_offset(f64::MAX));
    assert_eq!(timeline.scroll_offset(), 279_880.0);
    assert_eq!(timeline.dope_sheet(PANE).visible_range().end, 10_000);
    let top = timeline.dope_sheet(PANE).rows().next().unwrap().bounds.y;
    assert!(timeline.set_scroll_offset(timeline.scroll_offset() - 1.0));
    let moved = timeline.dope_sheet(PANE).rows().next().unwrap().bounds.y;
    assert_eq!(moved - top, 1.0);

    let taller = Rect::new(PANE.x, PANE.y, PANE.width, 240.0);
    assert!(timeline.set_track_viewport_height(f64::from(taller.height)));
    assert_eq!(timeline.scroll_offset(), 279_760.0);
    assert_eq!(timeline.dope_sheet(taller).visible_range().end, 10_000);
}

#[test]
fn collapsed_parents_hide_descendants_but_not_unrelated_rows() {
    let mut group = TimelineTrack::group(TrackId(89), "Group");
    group.collapsed = true;
    let mut subgroup = TimelineTrack::group(TrackId(90), "Subgroup");
    subgroup.parent = Some(group.id);
    let mut child = TimelineTrack::events(TrackId(91), "Child", vec![event(1, 1.0)]).unwrap();
    child.parent = Some(subgroup.id);
    let other = TimelineTrack::group(TrackId(92), "Other");
    let mut timeline = TimelineController::new(
        TimelineSnapshot::new(vec![group, subgroup, child, other]).unwrap(),
    );
    let ids = |timeline: &TimelineController| {
        timeline
            .dope_sheet(PANE)
            .rows()
            .map(|row| row.track.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&timeline), [TrackId(89), TrackId(92)]);
    assert!(timeline.set_track_collapsed(TrackId(89), false));
    assert_eq!(
        ids(&timeline),
        [TrackId(89), TrackId(90), TrackId(91), TrackId(92)]
    );
    assert!(timeline.set_track_collapsed(TrackId(90), true));
    assert_eq!(ids(&timeline), [TrackId(89), TrackId(90), TrackId(92)]);
}

#[test]
fn playhead_scrub_reports_phases_and_restores_host_position_on_cancel() {
    let mut timeline = TimelineController::new(snapshot().0);
    timeline.set_frame_rate(FrameRate::Fps24);
    timeline.set_snap_mode(TimeSnapMode::WholeFrames);
    assert!(timeline.set_playhead(0.33));
    let begin = timeline.begin_scrub(106.0).unwrap();
    assert_eq!(begin.phase, EditPhase::Begin);
    assert!((begin.time_secs - 25.0 / 24.0).abs() < 1e-12);
    assert!(!timeline.set_playhead(10.0));
    assert_eq!(timeline.begin_scrub(110.0), Err(TimelineError::Busy));
    assert!(
        timeline
            .scrub_to(TransactionId::allocate(), 135.0)
            .is_none()
    );
    let live = timeline.scrub_to(begin.id, 206.3).unwrap();
    assert_eq!((live.id, live.phase), (begin.id, EditPhase::Live));
    assert!((live.time_secs - 50.0 / 24.0).abs() < 1e-12);
    assert_eq!(
        escape(&mut timeline, SECONDARY),
        TimelineKeyOutcome::Ignored
    );
    assert_eq!(timeline.active_transaction(), Some(begin.id));
    assert_eq!(timeline.playhead(), live.time_secs);
    let TimelineKeyOutcome::Cancelled(TimelineCancel::Scrub(cancelled)) =
        escape(&mut timeline, SeatId::PRIMARY)
    else {
        panic!("expected Escape to end the scrub")
    };
    assert_eq!(
        (cancelled.id, cancelled.phase, cancelled.time_secs),
        (begin.id, EditPhase::Cancel, 0.33)
    );
    assert!(timeline.commit_scrub(begin.id).is_none());
    let second = timeline.begin_scrub_for_seat(SECONDARY, 250.0).unwrap();
    assert_eq!(
        escape(&mut timeline, SeatId::PRIMARY),
        TimelineKeyOutcome::Ignored
    );
    let commit = timeline.commit_scrub(second.id).unwrap();
    assert_eq!(
        (commit.id, commit.phase, timeline.playhead()),
        (second.id, EditPhase::Commit, 2.5)
    );
}

#[test]
fn key_drags_use_the_owning_seats_range_anchor_and_escape() {
    let owner = SECONDARY;
    let other = SeatId::PRIMARY;
    for pane in [TimelinePane::DopeSheet, TimelinePane::CurveEditor] {
        let (initial, [a, b, _]) = snapshot();
        let mut timeline = TimelineController::new(initial);
        let previous = TimelineSelectId::Key(NUMERIC, a.into());
        let target = TimelineSelectId::Key(NUMERIC, b.into());
        assert!(timeline.select(other, previous, Modifiers::default()));

        let grab = [200.0, 168.0];
        let edit = match pane {
            TimelinePane::DopeSheet => timeline.begin_key_drag_for_seat(owner, target, grab[0]),
            TimelinePane::CurveEditor => {
                timeline.begin_curve_key_drag_for_seat(owner, target, grab, CURVES)
            }
        }
        .unwrap();
        let cursor = timeline.selection().cursor(owner).unwrap();
        assert_eq!(
            (cursor.anchor, cursor.range_head),
            (Some(target), Some(target))
        );
        assert_eq!(
            timeline.selection().cursor(other).unwrap().anchor,
            Some(previous)
        );
        assert!(timeline.drag_keys(edit, [grab[0] + 25.0, grab[1]]));
        assert_eq!(escape(&mut timeline, other), TimelineKeyOutcome::Ignored);
        assert_eq!(timeline.active_transaction(), Some(edit));
        assert_eq!(position(timeline.snapshot(), NUMERIC, b), [2.25, 1.0]);

        assert_eq!(
            escape(&mut timeline, owner),
            TimelineKeyOutcome::Cancelled(TimelineCancel::Edit(edit))
        );
        assert_eq!(timeline.active_transaction(), None);
        assert_eq!(position(timeline.snapshot(), NUMERIC, b), [2.0, 1.0]);
    }
}

#[test]
fn marquee_and_multitrack_drag_snap_cancel_reject_and_commit_as_one_undo() {
    let (snapshot, [a, b, c]) = snapshot();
    let mut timeline = TimelineController::new(snapshot);
    timeline.set_frame_rate(FrameRate::Fps24);
    timeline.set_snap_mode(TimeSnapMode::WholeFrames);
    let seat = SeatId::PRIMARY;
    let anchor = TimelineSelectId::Key(NUMERIC, a.into());
    timeline.select_marquee(
        seat,
        TimelinePane::DopeSheet,
        PANE,
        Rect::new(85.0, 4.0, 130.0, 50.0),
        Modifiers::default(),
    );
    assert_eq!(timeline.selection().len(), 3);
    let outside = TimelineSelectId::Key(NUMERIC, c.into());
    assert!(timeline.select(
        seat,
        outside,
        Modifiers {
            shift: true,
            ..Default::default()
        }
    ));
    assert_eq!(timeline.selection().len(), 4);
    assert!(timeline.select(
        seat,
        outside,
        Modifiers {
            ctrl: true,
            ..Default::default()
        }
    ));
    assert_eq!(timeline.selection().len(), 3);
    let selected_positions = |snapshot: &TimelineSnapshot| {
        [
            position(snapshot, NUMERIC, a)[0],
            position(snapshot, NUMERIC, b)[0],
            position(snapshot, EVENTS, KeyId::Event(8))[0],
        ]
    };
    let before = [1.0, 2.0, 1.5];
    let after = [1.25, 2.25, 1.75];
    let mut document = Document::default();
    let first = timeline.begin_key_drag(anchor, 102.0).unwrap();
    assert_eq!(timeline.edit_phase(), Some(EditPhase::Begin));
    assert!(timeline.drag_keys(first, [127.8, f64::NAN]));
    assert_eq!(timeline.edit_phase(), Some(EditPhase::Live));
    assert_eq!(selected_positions(timeline.snapshot()), after);
    assert_eq!(
        escape(&mut timeline, SeatId::PRIMARY),
        TimelineKeyOutcome::Cancelled(TimelineCancel::Edit(first))
    );
    assert_eq!(selected_positions(timeline.snapshot()), before);
    assert_eq!(timeline.commit_edit(first, &mut document), Ok(None));
    assert_eq!(document.attempts, 0);
    let second = timeline.begin_key_drag(anchor, 102.0).unwrap();
    assert!(timeline.drag_keys(second, [127.8, 0.0]));
    document.reject = true;
    assert_eq!(timeline.commit_edit(second, &mut document), Err("rejected"));
    assert_eq!(selected_positions(timeline.snapshot()), before);
    assert_eq!(selected_positions(&document.snapshot), before);
    assert!(document.undo.is_empty());
    assert_eq!(timeline.commit_edit(second, &mut document), Ok(None));
    document.reject = false;
    let third = timeline.begin_key_drag(anchor, 102.0).unwrap();
    for x in [113.5, 123.0, 127.8] {
        assert!(timeline.drag_keys(third, [x, 0.0]));
    }
    // Colliding with an unselected key rejects the entire Live sample, even across tracks.
    assert!(!timeline.drag_keys(third, [302.0, 0.0]));
    assert_eq!(selected_positions(timeline.snapshot()), after);
    assert_eq!(timeline.commit_edit(third, &mut document), Ok(Some(third)));
    assert_eq!(timeline.commit_edit(third, &mut document), Ok(None));
    assert_eq!(document.attempts, 2);
    assert_eq!(document.undo.len(), 1);
    assert_eq!(document.undo[0].changes().len(), 2);
    assert_eq!(selected_positions(&document.snapshot), after);
    for direction in [
        TimelineDirection::Reverse,
        TimelineDirection::Reverse,
        TimelineDirection::Forward,
    ] {
        timeline
            .apply_transaction(&document.undo[0], direction)
            .unwrap();
        let expected = if direction == TimelineDirection::Forward {
            after
        } else {
            before
        };
        assert_eq!(selected_positions(timeline.snapshot()), expected);
    }
}

#[test]
fn numeric_and_event_keys_keep_subframe_spacing_at_large_times() {
    let start = 10_000.0;
    let gap = 0.00125;
    let (model, key) = {
        let mut curve = BezierCurve::new(9_999.0..=10_001.0, -1.0..=1.0).unwrap();
        let key = curve.add_key([start as f32, 0.0]).unwrap();
        let tracks = vec![
            TimelineTrack::numeric(NUMERIC, "Numeric", curve),
            TimelineTrack::events(EVENTS, "Events", vec![event(1, start + gap)]).unwrap(),
        ];
        (TimelineSnapshot::new(tracks).unwrap(), key)
    };
    let mut timeline = TimelineController::new(model);
    *timeline.time_axis_mut() = TimeAxisTransform::new(start, 100_000.0);
    timeline.set_frame_rate(FrameRate::Fps24);
    timeline.set_snap_mode(TimeSnapMode::SubFrame(100));
    let numeric = TimelineSelectId::Key(NUMERIC, key.into());
    let marker = TimelineSelectId::Key(EVENTS, KeyId::Event(1));
    assert!(timeline.select(SeatId::PRIMARY, numeric, Modifiers::default()));
    assert!(timeline.select(
        SeatId::PRIMARY,
        marker,
        Modifiers {
            ctrl: true,
            ..Default::default()
        }
    ));
    let edit = timeline.begin_key_drag(numeric, 0.0).unwrap();
    assert!(timeline.drag_keys(edit, [42.0, 0.0]));
    let numeric_time = position(timeline.snapshot(), NUMERIC, key)[0];
    let event_time = position(timeline.snapshot(), EVENTS, KeyId::Event(1))[0];
    let to_x = |time| timeline.time_axis().time_to_screen(time);
    let delta_x = 100_000.0 / 2_400.0;
    assert!((to_x(numeric_time) - delta_x).abs() < 1e-5);
    assert!((to_x(event_time) - delta_x - gap * 100_000.0).abs() < 1e-5);
    assert_eq!(
        timeline
            .dope_sheet(PANE)
            .hit_test([delta_x as f32, 14.0], 2.0),
        Some(numeric)
    );
    assert_eq!(
        timeline
            .curve_editor(CURVES, 120.0)
            .hit_key([delta_x as f32, 200.0], 2.0),
        Some(numeric)
    );
    assert_eq!(timeline.cancel(edit), Some(TimelineCancel::Edit(edit)));
    assert_eq!(position(timeline.snapshot(), NUMERIC, key)[0], start);
}

#[test]
fn invalid_later_track_keeps_the_entire_last_live_sample() {
    let (snapshot, [a, b, ..]) = snapshot();
    let mut timeline = TimelineController::new(snapshot);
    let numeric = TimelineSelectId::Key(NUMERIC, a.into());
    let marker = TimelineSelectId::Key(EVENTS, KeyId::Event(8));
    assert!(timeline.select(SeatId::PRIMARY, numeric, Modifiers::default()));
    for target in [TimelineSelectId::Key(NUMERIC, b.into()), marker] {
        assert!(timeline.select(
            SeatId::PRIMARY,
            target,
            Modifiers {
                ctrl: true,
                ..Default::default()
            }
        ));
    }
    let edit = timeline.begin_key_drag(numeric, 100.0).unwrap();
    // Both adjacent numeric keys move past a former neighbor position.
    assert!(timeline.drag_keys(edit, [220.0, 0.0]));
    let live = |timeline: &TimelineController| {
        [
            position(timeline.snapshot(), NUMERIC, a)[0],
            position(timeline.snapshot(), NUMERIC, b)[0],
            position(timeline.snapshot(), EVENTS, KeyId::Event(8))[0],
        ]
    };
    let before = live(&timeline);
    assert!((before[0] - 2.2).abs() < 1e-12);
    // The numeric edit would fit, but the event edit would cross its next key at 3s.
    assert!(!timeline.drag_keys(edit, [270.0, 0.0]));
    assert_eq!(live(&timeline), before);
    assert!(timeline.drag_keys(edit, [180.0, 0.0]));
    assert!((live(&timeline)[0] - 1.8).abs() < 1e-12);
}

#[test]
fn authoritative_snapshots_project_canonical_values_and_preserve_view_and_selection() {
    fn canonical_snapshot() -> TimelineSnapshot {
        let mut curve = BezierCurve::new(-2.0..=8.0, -4.0..=4.0).unwrap();
        curve.add_key([1.25, 0.0]).unwrap();
        curve.add_key([2.0, 1.0]).unwrap();
        curve.add_key([4.0, -1.0]).unwrap();
        TimelineSnapshot::new(vec![
            TimelineTrack::group(TrackId(4), "Inserted above"),
            TimelineTrack::numeric(NUMERIC, "Position", curve),
            TimelineTrack::group(TrackId(3), "After"),
        ])
        .unwrap()
    }

    let (initial, [key, ..]) = snapshot();
    let mut timeline = TimelineController::new(initial);
    let target = TimelineSelectId::Key(NUMERIC, key.into());
    timeline.set_mode(TimelineMode::Split);
    timeline.set_playhead(2.0);
    timeline.set_track_viewport_height(18.0);
    timeline.set_scroll_offset(3.0);
    timeline.value_axis_mut().pan_by(7.0);
    let value_axis = *timeline.value_axis();
    timeline.time_axis_mut().pan_by(4.0);
    let time_axis = *timeline.time_axis();
    timeline.select(
        SeatId::PRIMARY,
        TimelineSelectId::Track(EVENTS),
        Modifiers::default(),
    );
    timeline.select(
        SeatId::PRIMARY,
        target,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
    );
    let edit = timeline.begin_key_drag(target, 104.0).unwrap();
    assert!(timeline.drag_keys(edit, [131.0, 0.0]));
    let mut host = Document::default();
    assert_eq!(timeline.commit_edit(edit, &mut host), Ok(Some(edit)));
    assert!((position(timeline.snapshot(), NUMERIC, key)[0] - 1.27).abs() < 1e-12);

    assert_eq!(
        timeline.sync_authoritative_snapshot(10, canonical_snapshot()),
        Ok(true)
    );
    assert_eq!(position(timeline.snapshot(), NUMERIC, key)[0], 1.25);
    assert_eq!(timeline.scroll_offset(), 31.0);
    assert_eq!(timeline.selection().len(), 1);
    assert!(timeline.selection().contains(&target));
    assert_eq!(
        timeline.selection().cursor(SeatId::PRIMARY).unwrap().anchor,
        Some(target)
    );
    assert_eq!(
        (*timeline.time_axis(), *timeline.value_axis()),
        (time_axis, value_axis)
    );
    assert_eq!(
        (timeline.mode(), timeline.playhead()),
        (TimelineMode::Split, 2.0)
    );

    let next = timeline.begin_key_drag(target, 129.0).unwrap();
    assert!(timeline.drag_keys(next, [139.0, 0.0]));
    assert_eq!(
        timeline.sync_authoritative_snapshot(9, snapshot().0),
        Ok(false)
    );
    assert_eq!(
        timeline.sync_authoritative_snapshot(11, canonical_snapshot()),
        Err(TimelineError::Busy)
    );
    assert!((position(timeline.snapshot(), NUMERIC, key)[0] - 1.35).abs() < 1e-12);
    assert_eq!(timeline.cancel(edit), None);
    assert_eq!(timeline.cancel(next), Some(TimelineCancel::Edit(next)));
    assert_eq!(position(timeline.snapshot(), NUMERIC, key)[0], 1.25);
    assert_eq!(
        timeline.sync_authoritative_snapshot(11, canonical_snapshot()),
        Ok(true)
    );
}

#[test]
fn panning_and_zooming_keep_the_curve_drag_on_its_begin_axes() {
    let (snapshot, [a, ..]) = snapshot();
    let mut timeline = TimelineController::new(snapshot);
    let mut document = Document::default();
    let anchor = TimelineSelectId::Key(NUMERIC, a.into());
    let before = [1.0, 0.0];
    let at_key = |timeline: &TimelineController| {
        [
            timeline.time_axis().time_to_screen(before[0]),
            timeline.value_axis().value_to_screen(CURVES, before[1]),
        ]
    };
    let pan_and_zoom = |timeline: &mut TimelineController| {
        assert!(timeline.time_axis_mut().pan_by(20.0));
        assert!(timeline.value_axis_mut().pan_by(-16.0));
        assert!(timeline.time_axis_mut().zoom_at(0.0, 2.0));
        assert!(timeline.value_axis_mut().zoom_at(CURVES, 200.0, 2.0));
    };

    let down = at_key(&timeline);
    let stationary = timeline.begin_curve_key_drag(anchor, down, CURVES).unwrap();
    pan_and_zoom(&mut timeline);
    assert!(timeline.drag_keys(stationary, down));
    assert_eq!(position(timeline.snapshot(), NUMERIC, a), before);
    assert_eq!(timeline.commit_edit(stationary, &mut document), Ok(None));
    assert_eq!(document.attempts, 0);

    for commit in [false, true] {
        let down = at_key(&timeline);
        let pointer = [
            down[0] + timeline.time_axis().pixels_per_second() * 0.25,
            timeline.value_axis().value_to_screen(CURVES, 0.5),
        ];
        let edit = timeline.begin_curve_key_drag(anchor, down, CURVES).unwrap();
        pan_and_zoom(&mut timeline);
        assert!(timeline.drag_keys(edit, pointer));
        assert_eq!(position(timeline.snapshot(), NUMERIC, a), [1.25, 0.5]);
        if !commit {
            assert_eq!(
                escape(&mut timeline, SeatId::PRIMARY),
                TimelineKeyOutcome::Cancelled(TimelineCancel::Edit(edit))
            );
            assert_eq!(position(timeline.snapshot(), NUMERIC, a), before);
            assert_eq!(timeline.commit_edit(edit, &mut document), Ok(None));
        } else {
            assert_eq!(timeline.commit_edit(edit, &mut document), Ok(Some(edit)));
        }
    }
    assert_eq!(document.attempts, 1);
    let [edit] = document.undo.as_slice() else {
        panic!("expected a single committed drag");
    };
    let axes = (*timeline.time_axis(), *timeline.value_axis());
    for (direction, expected) in [
        (TimelineDirection::Reverse, before),
        (TimelineDirection::Forward, [1.25, 0.5]),
    ] {
        timeline.apply_transaction(edit, direction).unwrap();
        document
            .snapshot
            .apply_transaction(edit, direction)
            .unwrap();
        assert_eq!(position(timeline.snapshot(), NUMERIC, a), expected);
        assert_eq!(position(&document.snapshot, NUMERIC, a), expected);
        assert_eq!((*timeline.time_axis(), *timeline.value_axis()), axes);
    }
}

#[test]
fn box_scale_preserves_opposite_edge_and_rejects_crossing() {
    let (snapshot, [a, b, ..]) = snapshot();
    let mut timeline = TimelineController::new(snapshot);
    timeline.select_marquee(
        SeatId::PRIMARY,
        TimelinePane::DopeSheet,
        PANE,
        Rect::new(80.0, 0.0, 140.0, 28.0),
        Modifiers::default(),
    );
    let edit = timeline.begin_key_scale(ScaleHandle::Start, 100.0).unwrap();
    assert!(timeline.time_axis_mut().pan_by(20.0));
    assert!(timeline.time_axis_mut().zoom_at(0.0, 2.0));
    assert!(timeline.drag_keys(edit, [100.0, 0.0]));
    assert_eq!(position(timeline.snapshot(), NUMERIC, a)[0], 1.0);
    assert!(timeline.drag_keys(edit, [50.0, 0.0]));
    assert_eq!(position(timeline.snapshot(), NUMERIC, a)[0], 0.5);
    assert_eq!(position(timeline.snapshot(), NUMERIC, b)[0], 2.0);
    assert!(!timeline.drag_keys(edit, [240.0, 0.0]));
    assert_eq!(position(timeline.snapshot(), NUMERIC, a)[0], 0.5);
    let mut document = Document::default();
    assert_eq!(timeline.commit_edit(edit, &mut document), Ok(Some(edit)));
    assert_eq!(document.undo.len(), 1);
}

#[test]
fn both_panes_project_and_edit_the_same_keys_and_bezier_geometry() {
    let (snapshot, [a, b, ..]) = snapshot();
    let mut timeline = TimelineController::new(snapshot);
    let target = TimelineSelectId::Key(NUMERIC, b.into());
    let before = timeline
        .curve_editor(CURVES, 120.0)
        .segment(NUMERIC, a)
        .unwrap();
    let drag = timeline.begin_key_drag(target, 200.0).unwrap();
    assert!(timeline.drag_keys(drag, [237.5, 0.0]));
    let sheet = timeline.dope_sheet(PANE);
    let editor = timeline.curve_editor(CURVES, 120.0);
    assert!(std::ptr::eq(sheet.time_axis(), editor.time_axis()));
    let updated = editor.segment(NUMERIC, a).unwrap();
    assert_ne!(updated, before);
    let canvas = timeline.snapshot().track(NUMERIC).unwrap().curve().unwrap();
    assert_eq!(updated, CurveSegment::Bezier(canvas.segment(a).unwrap()));
    assert_eq!(updated, editor.segments(NUMERIC).next().unwrap());
    let [x, y] = editor.data_to_screen([2.375, 1.0]);
    assert_eq!(x, 237.5);
    assert_eq!(editor.hit_key([x as f32, y as f32], 3.0), Some(target));
    assert_eq!(sheet.hit_test([x as f32, 14.0], 3.0), Some(target));
    let mut document = Document::default();
    assert_eq!(timeline.commit_edit(drag, &mut document), Ok(Some(drag)));
    let reverse = timeline
        .begin_curve_key_drag(target, [x, y], CURVES)
        .unwrap();
    assert!(timeline.drag_keys(reverse, [x - 50.0, y - 32.0]));
    assert_eq!(position(timeline.snapshot(), NUMERIC, b), [1.875, 2.0]);
    assert_eq!(
        timeline.dope_sheet(PANE).hit_test([187.5, 14.0], 3.0),
        Some(target)
    );
    timeline.cancel(reverse).unwrap();
    assert_eq!(
        timeline.curve_editor(CURVES, 120.0).segment(NUMERIC, a),
        Some(updated)
    );
}

#[test]
fn tangent_drag_and_modes_share_one_batch_with_cancel_and_rejection_rollback() {
    let (snapshot, [a, b, c]) = snapshot();
    let mut timeline = TimelineController::new(snapshot);
    let mut document = Document::default();
    timeline.select(
        SeatId::PRIMARY,
        TimelineSelectId::Key(NUMERIC, b.into()),
        Modifiers::default(),
    );
    let read = |timeline: &TimelineController| {
        timeline
            .curve_editor(CURVES, 120.0)
            .segment(NUMERIC, b)
            .unwrap()
    };
    let original = read(&timeline);
    let change = |timeline: &mut TimelineController| {
        let handle = timeline
            .curve_editor(CURVES, 120.0)
            .tangent_handle(NUMERIC, b, TangentSide::Out)
            .unwrap();
        let pointer = timeline
            .curve_editor(CURVES, 120.0)
            .data_to_screen(handle.point)
            .map(|p| p as f32);
        assert_eq!(
            timeline
                .curve_editor(CURVES, 120.0)
                .hit_tangent(pointer, 3.0),
            Some(handle)
        );
        let id = timeline
            .begin_tangent_edit(handle.track, handle.key, handle.side)
            .unwrap();
        assert!(timeline.drag_tangent(id, [0.5, 0.6]));
        assert_eq!(
            timeline
                .curve_editor(CURVES, 120.0)
                .tangent_mode(NUMERIC, b),
            Some(CurveTangentMode::Aligned)
        );
        assert!(timeline.set_tangent_mode(id, CurveTangentMode::Broken));
        assert!(timeline.drag_tangent(id, [0.7, 0.9]));
        assert_ne!(read(timeline), original);
        id
    };
    let cancelled = change(&mut timeline);
    assert_eq!(
        escape(&mut timeline, SeatId::PRIMARY),
        TimelineKeyOutcome::Cancelled(TimelineCancel::Edit(cancelled))
    );
    assert_eq!(read(&timeline), original);
    let rejected = change(&mut timeline);
    document.reject = true;
    assert_eq!(
        timeline.commit_edit(rejected, &mut document),
        Err("rejected")
    );
    assert_eq!(read(&timeline), original);
    let committed = change(&mut timeline);
    document.reject = false;
    assert_eq!(
        timeline.commit_edit(committed, &mut document),
        Ok(Some(committed))
    );
    assert_eq!(document.undo.len(), 1);
    assert_eq!(document.undo[0].changes().len(), 1);
    let curve = document.snapshot.track(NUMERIC).unwrap().curve().unwrap();
    assert_eq!(curve.keys()[1].mode, TangentMode::Broken);
    assert_eq!(curve.keys()[1].out_tangent, [0.7, 0.9]);
    assert_ne!(curve.keys()[1].in_tangent, [-0.7, -0.9]);
    let committed_in = CurveSegment::Bezier(curve.segment(a).unwrap());
    let step = timeline
        .begin_tangent_edit(NUMERIC, b, TangentSide::Out)
        .unwrap();
    assert!(timeline.set_tangent_mode(step, CurveTangentMode::Constant));
    assert_eq!(
        read(&timeline),
        CurveSegment::Constant {
            start: [2.0, 1.0],
            end: [4.0, -1.0]
        }
    );
    assert_eq!(
        timeline
            .curve_editor(CURVES, 120.0)
            .tangent_handle(NUMERIC, c, TangentSide::In),
        None
    );
    assert_eq!(
        timeline
            .snapshot()
            .track(NUMERIC)
            .unwrap()
            .sample_curve(3.99),
        Some(1.0)
    );
    assert_eq!(
        timeline
            .snapshot()
            .track(NUMERIC)
            .unwrap()
            .sample_curve(4.0),
        Some(-1.0)
    );
    document.reject = true;
    assert_eq!(timeline.commit_edit(step, &mut document), Err("rejected"));
    assert!(matches!(read(&timeline), CurveSegment::Bezier(_)));
    let incoming = timeline
        .begin_tangent_edit(NUMERIC, b, TangentSide::In)
        .unwrap();
    assert!(timeline.set_tangent_mode(incoming, CurveTangentMode::Linear));
    assert!(timeline.set_tangent_mode(incoming, CurveTangentMode::Auto));
    assert!(timeline.drag_tangent(incoming, [-0.25, 0.2]));
    assert_ne!(
        timeline.curve_editor(CURVES, 120.0).segment(NUMERIC, a),
        Some(committed_in)
    );
    timeline.cancel(incoming).unwrap();
}

#[test]
fn value_zoom_pan_and_fit_never_modify_shared_time_projection() {
    let mut timeline = TimelineController::new(snapshot().0);
    let initial = *timeline.time_axis();
    let [min, max] = timeline.curve_editor(CURVES, 120.0).value_extent().unwrap();
    let value = timeline.value_axis_mut();
    assert!(value.fit_values(CURVES, min, max, 20.0));
    assert_eq!(value.value_to_screen(CURVES, max), 140.0);
    assert_eq!(value.value_to_screen(CURVES, min), 260.0);
    let anchor = value.screen_to_value(CURVES, 180.0);
    assert!(value.zoom_at(CURVES, 180.0, 2.0));
    assert!((value.value_to_screen(CURVES, anchor) - 180.0).abs() < 1e-9);
    assert!(value.pan_by(40.0));
    assert!((value.value_to_screen(CURVES, anchor) - 220.0).abs() < 1e-9);
    assert!(value.grid(CURVES).is_some_and(|grid| {
        grid.ticks
            .iter()
            .any(|tick| tick.major && tick.data == 0.0 && tick.label.parse::<f64>() == Ok(0.0))
    }));
    assert!(value.fit_values(CURVES, min, max, 0.0));
    for endpoint in [min, max] {
        let y = value.value_to_screen(CURVES, endpoint) as f32;
        assert!((CURVES.y..(CURVES.y + CURVES.height)).contains(&y));
    }
    assert_eq!(*timeline.time_axis(), initial);
}

#[test]
fn value_fit_rejects_ranges_outside_pan_and_zoom_limits() {
    let initial = ValueAxisTransform::default();
    for [min, max] in [[1.0e24, 1.0e24], [-1.0e24, -1.0e24], [-1.0e9, 1.0e9]] {
        let mut axis = initial;
        assert!(!axis.fit_values(CURVES, min, max, 16.0));
        assert_eq!(axis, initial);
    }
}

#[test]
fn authoritative_track_lock_rejects_the_entire_in_flight_drag() {
    let (initial, [key, ..]) = snapshot();
    let mut timeline = TimelineController::new(initial);
    let curve_key = TimelineSelectId::Key(NUMERIC, key.into());
    let event_key = KeyId::Event(8);
    timeline.select_marquee(
        SeatId::PRIMARY,
        TimelinePane::DopeSheet,
        PANE,
        Rect::new(90.0, 0.0, 120.0, 55.0),
        Modifiers::default(),
    );
    let attempt = timeline.begin_key_drag(curve_key, 100.0).unwrap();
    assert!(timeline.drag_keys(attempt, [150.0, 0.0]));
    assert_eq!(position(timeline.snapshot(), NUMERIC, key)[0], 1.5);
    assert_eq!(position(timeline.snapshot(), EVENTS, event_key)[0], 2.0);
    assert_eq!(
        timeline.sync_authoritative_snapshot(1, snapshot_with_locks(true, false).0),
        Err(TimelineError::Busy)
    );

    let mut host = Document {
        snapshot: snapshot_with_locks(true, false).0,
        ..Document::default()
    };
    assert_eq!(timeline.commit_edit(attempt, &mut host), Err("uneditable"));
    assert_eq!(host.attempts, 1);
    assert!(host.undo.is_empty());
    for snapshot in [&host.snapshot, timeline.snapshot()] {
        assert_eq!(position(snapshot, NUMERIC, key)[0], 1.0);
        assert_eq!(position(snapshot, EVENTS, event_key)[0], 1.5);
    }

    let mut accepted = TimelineController::new(snapshot().0);
    let accepted_id = accepted.begin_key_drag(curve_key, 100.0).unwrap();
    assert!(accepted.drag_keys(accepted_id, [150.0, 0.0]));
    let mut accepted_host = Document::default();
    accepted
        .commit_edit(accepted_id, &mut accepted_host)
        .unwrap()
        .unwrap();
    let history = &accepted_host.undo[0];
    host.snapshot
        .replay_transaction(history, TimelineDirection::Forward)
        .unwrap();
    assert_eq!(position(&host.snapshot, NUMERIC, key)[0], 1.5);
    host.snapshot
        .replay_transaction(history, TimelineDirection::Reverse)
        .unwrap();
    assert_eq!(position(&host.snapshot, NUMERIC, key)[0], 1.0);
}

#[test]
fn transaction_conflicts_preflight_all_targets() {
    let (snapshot, [a, ..]) = snapshot();
    let mut timeline = TimelineController::new(snapshot);
    timeline.select_marquee(
        SeatId::PRIMARY,
        TimelinePane::DopeSheet,
        PANE,
        Rect::new(90.0, 0.0, 120.0, 55.0),
        Modifiers::default(),
    );
    let edit = timeline
        .begin_key_drag(TimelineSelectId::Key(NUMERIC, a.into()), 100.0)
        .unwrap();
    assert!(timeline.drag_keys(edit, [127.0, 0.0]));
    let mut doc = Document::default();
    timeline.commit_edit(edit, &mut doc).unwrap().unwrap();
    let (model, _) = self::snapshot();
    let mut conflicting = TimelineController::new(model);
    let event_id = TimelineSelectId::Key(EVENTS, KeyId::Event(8));
    let edit = conflicting.begin_key_drag(event_id, 150.0).unwrap();
    assert!(conflicting.drag_keys(edit, [140.0, 0.0]));
    conflicting
        .commit_edit(edit, &mut Document::default())
        .unwrap()
        .unwrap();
    assert_eq!(
        conflicting.apply_transaction(&doc.undo[0], TimelineDirection::Forward),
        Err(TimelineError::Conflict(EVENTS))
    );
    assert_eq!(position(conflicting.snapshot(), NUMERIC, a)[0], 1.0);
    assert_eq!(
        position(conflicting.snapshot(), EVENTS, KeyId::Event(8))[0],
        1.4
    );
}

fn press(
    timeline: &mut TimelineController,
    document: &mut Document,
    key: KeyCode,
    modifiers: Modifiers,
    pane: TimelinePane,
) -> Result<TimelineKeyOutcome<TransactionId>, TimelineCommandError<&'static str>> {
    let bounds = match pane {
        TimelinePane::DopeSheet => PANE,
        TimelinePane::CurveEditor => CURVES,
    };
    timeline.handle_key(
        TimelineKeyInput {
            key: &key,
            modifiers,
            seat: SeatId::PRIMARY,
            pane,
            bounds,
        },
        document,
    )
}

fn character(key: &str) -> KeyCode {
    KeyCode::Character(key.into())
}

fn select_keys(timeline: &mut TimelineController, ids: &[TimelineSelectId]) {
    timeline.clear_selection();
    for &id in ids {
        assert!(timeline.select(
            SeatId::PRIMARY,
            id,
            Modifiers {
                ctrl: true,
                ..Default::default()
            }
        ));
    }
}

#[test]
fn keyboard_insert_and_delete_batch_reindexes_events_through_rejection_undo_and_redo() {
    let mut doc = Document::default();
    let mut timeline = TimelineController::new(snapshot().0);
    let pane = TimelinePane::DopeSheet;
    let event_at =
        |model: &TimelineSnapshot, id| model.track(EVENTS).unwrap().key_position(KeyId::Event(id));
    let attempt = |timeline: &mut TimelineController, doc: &mut Document, key| {
        press(timeline, doc, key, Modifiers::default(), pane)
    };
    select_keys(
        &mut timeline,
        &[
            TimelineSelectId::Track(NUMERIC),
            TimelineSelectId::Track(EVENTS),
        ],
    );
    assert!(timeline.set_playhead(1.25));
    let sampled = timeline
        .snapshot()
        .track(NUMERIC)
        .unwrap()
        .sample_curve_f64(1.25)
        .unwrap();
    doc.reject = true;
    assert_eq!(
        attempt(&mut timeline, &mut doc, character("I")),
        Err(TimelineCommandError::Rejected("rejected"))
    );
    assert_eq!(event_at(timeline.snapshot(), 8), Some([1.5, 0.0]));
    assert!(
        timeline
            .selection()
            .contains(&TimelineSelectId::Track(EVENTS))
    );
    doc.reject = false;
    assert!(matches!(
        attempt(&mut timeline, &mut doc, KeyCode::Insert),
        Ok(TimelineKeyOutcome::Committed(_))
    ));
    assert_eq!(doc.undo.len(), 1);
    let insert = doc.undo[0].clone();
    assert_eq!(insert.edit(), &TimelineEdit::InsertKeys);
    assert_eq!(insert.changes().len(), 2);
    let numeric = doc.snapshot.track(NUMERIC).unwrap().curve().unwrap().keys()[1];
    assert_eq!(numeric.position_f64(), [1.25, f64::from(sampled)]);
    let inserted = &doc.snapshot.track(EVENTS).unwrap().event_keys().unwrap()[0];
    assert_eq!(inserted.label.as_str(), "Sound");
    let event_id = inserted.id;
    assert_ne!(event_id, 8);
    assert_ne!(event_id, 9);
    let keys = [
        TimelineSelectId::Key(NUMERIC, numeric.id.into()),
        TimelineSelectId::Key(EVENTS, KeyId::Event(event_id)),
    ];
    assert!(keys.iter().all(|key| timeline.selection().contains(key)));

    for direction in [
        TimelineDirection::Reverse,
        TimelineDirection::Reverse,
        TimelineDirection::Forward,
    ] {
        timeline.apply_transaction(&insert, direction).unwrap();
        doc.snapshot.apply_transaction(&insert, direction).unwrap();
        let expected = (direction == TimelineDirection::Forward).then_some([1.25, 0.0]);
        for model in [timeline.snapshot(), &doc.snapshot] {
            assert_eq!(event_at(model, event_id), expected);
            assert_eq!(event_at(model, 8), Some([1.5, 0.0]));
            assert_eq!(event_at(model, 9), Some([3.0, 0.0]));
        }
        assert!(timeline.selection().is_empty());
    }

    select_keys(&mut timeline, &keys);
    doc.reject = true;
    assert_eq!(
        attempt(&mut timeline, &mut doc, KeyCode::Backspace),
        Err(TimelineCommandError::Rejected("rejected"))
    );
    assert!(keys.iter().all(|key| timeline.selection().contains(key)));
    assert_eq!(event_at(timeline.snapshot(), event_id), Some([1.25, 0.0]));
    doc.reject = false;
    assert!(matches!(
        attempt(&mut timeline, &mut doc, KeyCode::Delete),
        Ok(TimelineKeyOutcome::Committed(_))
    ));
    assert_eq!(doc.undo[1].edit(), &TimelineEdit::DeleteKeys);
    assert!(timeline.selection().is_empty());
    assert_eq!(doc.undo[1].changes().len(), 2);
    assert_eq!(event_at(&doc.snapshot, event_id), None);
    let survivor = TimelineSelectId::Key(EVENTS, KeyId::Event(9));
    select_keys(&mut timeline, &[survivor]);
    for direction in [TimelineDirection::Reverse, TimelineDirection::Forward] {
        timeline.apply_transaction(&doc.undo[1], direction).unwrap();
        let expected = (direction == TimelineDirection::Reverse).then_some([1.25, 0.0]);
        assert_eq!(event_at(timeline.snapshot(), event_id), expected);
        assert_eq!(event_at(timeline.snapshot(), 8), Some([1.5, 0.0]));
        assert_eq!(event_at(timeline.snapshot(), 9), Some([3.0, 0.0]));
        assert!(timeline.selection().contains(&survivor));
    }
}

#[test]
fn clipboard_keeps_subframe_offsets_authored_tangents_holds_and_event_labels() {
    fn with_metadata() -> (TimelineSnapshot, [CurveKeyId; 4]) {
        let mut curve = BezierCurve::new(0.0..=30.0, -4.0..=4.0).unwrap();
        let keys = [[1.0, 0.0], [1.25, 1.0], [2.0, -1.0], [2.5, 0.5]]
            .map(|point| curve.add_key(point).unwrap());
        for (id, mode) in keys.into_iter().zip([
            TangentMode::Linked,
            TangentMode::Broken,
            TangentMode::Linear,
            TangentMode::Auto,
        ]) {
            assert!(curve.set_tangent_mode(id, TangentMode::Broken));
            assert!(curve.drag_tangent(id, TangentSide::In, [-0.1, 0.3]));
            assert!(curve.drag_tangent(id, TangentSide::Out, [0.2, 0.22]));
            assert!(curve.set_tangent_mode(id, mode));
        }
        let time_secs = 1.125 + 2_f64.powi(-32);
        let event = EventKey {
            id: 0,
            time_secs,
            label: "Slate A".into(),
        };
        let tracks = vec![
            TimelineTrack::events(EVENTS, "Sound", vec![event]).unwrap(),
            TimelineTrack::numeric(NUMERIC, "Position", curve),
        ];
        (TimelineSnapshot::new(tracks).unwrap(), keys)
    }

    let (snapshot, ids) = with_metadata();
    let mut timeline = TimelineController::new(snapshot);
    let mut doc = Document {
        snapshot: with_metadata().0,
        attempts: 0,
        undo: Vec::new(),
        reject: false,
    };
    let tangent = timeline
        .begin_tangent_edit(NUMERIC, ids[1], TangentSide::Out)
        .unwrap();
    assert!(timeline.set_tangent_mode(tangent, CurveTangentMode::Constant));
    timeline.commit_edit(tangent, &mut doc).unwrap().unwrap();
    let original = timeline
        .snapshot()
        .track(NUMERIC)
        .unwrap()
        .curve()
        .unwrap()
        .keys()
        .to_vec();
    let original_event = timeline
        .snapshot()
        .track(EVENTS)
        .unwrap()
        .event_keys()
        .unwrap()[0]
        .clone();
    let mut selection = vec![TimelineSelectId::Key(EVENTS, KeyId::Event(0))];
    selection.extend(ids.map(|id| TimelineSelectId::Key(NUMERIC, id.into())));
    select_keys(&mut timeline, &selection);
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let cmd = Modifiers {
        meta: true,
        ..Default::default()
    };
    let pane = TimelinePane::CurveEditor;
    assert_eq!(
        press(&mut timeline, &mut doc, character("c"), ctrl, pane),
        Ok(TimelineKeyOutcome::Copied(5))
    );
    let clipboard = timeline.clipboard().clone();
    assert_eq!(
        clipboard.keys()[0].time_offset,
        original_event.time_secs - 1.0
    );

    // The event channel stages a new key before the numeric channel discovers its collision.
    assert!(timeline.set_playhead(2.0));
    assert_eq!(
        press(&mut timeline, &mut doc, character("v"), cmd, pane),
        Err(TimelineCommandError::Invalid(
            TimelineError::InvalidPosition
        ))
    );
    assert_eq!(doc.attempts, 1);
    assert_eq!(
        timeline
            .snapshot()
            .track(EVENTS)
            .unwrap()
            .event_keys()
            .unwrap(),
        std::slice::from_ref(&original_event)
    );
    assert!(
        selection
            .iter()
            .all(|key| timeline.selection().contains(key))
    );

    assert!(timeline.set_playhead(4.0));
    assert!(matches!(
        press(&mut timeline, &mut doc, character("D"), ctrl, pane),
        Ok(TimelineKeyOutcome::Committed(_))
    ));
    assert_eq!(doc.undo[1].edit(), &TimelineEdit::DuplicateKeys);
    assert_eq!(doc.undo[1].changes().len(), 2);
    assert_eq!(timeline.clipboard(), &clipboard);
    assert!(timeline.set_playhead(8.0));
    assert!(matches!(
        press(&mut timeline, &mut doc, character("v"), cmd, pane),
        Ok(TimelineKeyOutcome::Committed(_))
    ));
    assert_eq!(doc.undo[2].edit(), &TimelineEdit::InsertKeys);
    assert_eq!(doc.undo[2].changes().len(), 2);
    let keys = doc.snapshot.track(NUMERIC).unwrap().curve().unwrap().keys();
    let events = doc.snapshot.track(EVENTS).unwrap().event_keys().unwrap();
    for (index, base) in [4.0, 8.0].into_iter().enumerate() {
        let event = &events[index + 1];
        assert_eq!(event.time_secs, base + original_event.time_secs - 1.0);
        assert_eq!(event.label, original_event.label);
        assert_ne!(event.id, original_event.id);
        assert_eq!(
            doc.snapshot
                .track(EVENTS)
                .unwrap()
                .key_position(KeyId::Event(event.id)),
            Some([event.time_secs, 0.0])
        );
        for (source, copy) in original.iter().zip(&keys[(index + 1) * 4..(index + 2) * 4]) {
            assert_ne!(source.id, copy.id);
            assert_eq!(copy.x(), base + source.x() - 1.0);
            assert_eq!(copy.position[1], source.position[1]);
            assert_eq!(copy.mode, source.mode);
            for (a, b) in source
                .in_tangent
                .into_iter()
                .chain(source.out_tangent)
                .zip(copy.in_tangent.into_iter().chain(copy.out_tangent))
            {
                assert!((a - b).abs() < 1e-14);
            }
            if source.id == ids[1] {
                assert_eq!(
                    timeline
                        .curve_editor(CURVES, 120.0)
                        .tangent_mode(NUMERIC, copy.id),
                    Some(CurveTangentMode::Constant)
                );
            }
        }
    }
    assert_ne!(events[1].id, events[2].id);
}

#[test]
fn curve_keyboard_navigation_frames_displayed_curves_and_steps_in_frames() {
    let mut shown = BezierCurve::new(0.0..=30.0, -4.0..=4.0).unwrap();
    let a = shown.add_key([1.0, 0.0]).unwrap();
    let b = shown.add_key([2.0, 1.0]).unwrap();
    shown.add_key([4.0, -1.0]).unwrap();
    let mut hidden = BezierCurve::new(0.0..=80.0, -4.0..=4.0).unwrap();
    hidden.add_key([70.0, 3.0]).unwrap();
    let initial = TimelineSnapshot::new(vec![
        TimelineTrack::numeric(NUMERIC, "Shown", shown),
        TimelineTrack::events(EVENTS, "Events", vec![event(9, 3.0)]).unwrap(),
        TimelineTrack::numeric(TrackId(3), "Offscreen row", hidden),
    ])
    .unwrap();
    let mut timeline = TimelineController::new(initial);
    let mut doc = Document::default();
    timeline.set_mode(TimelineMode::Split);
    timeline.set_track_viewport_height(28.0);
    timeline.set_frame_rate(FrameRate::Fps24);
    let mut key = |timeline: &mut TimelineController, key, shift| {
        press(
            timeline,
            &mut doc,
            key,
            Modifiers {
                shift,
                ..Default::default()
            },
            TimelinePane::CurveEditor,
        )
        .unwrap()
    };
    let event = TimelineSelectId::Key(EVENTS, KeyId::Event(9));
    select_keys(&mut timeline, &[event]);
    assert_eq!(
        key(&mut timeline, KeyCode::Home, false),
        TimelineKeyOutcome::Playhead(1.0)
    );
    assert_eq!(
        key(&mut timeline, KeyCode::End, false),
        TimelineKeyOutcome::Playhead(4.0)
    );
    assert_eq!(
        key(&mut timeline, KeyCode::Arrow(NavDirection::Left), false),
        TimelineKeyOutcome::Playhead(95.0 / 24.0)
    );
    assert_eq!(
        key(&mut timeline, KeyCode::Arrow(NavDirection::Right), true),
        TimelineKeyOutcome::Playhead(105.0 / 24.0)
    );
    select_keys(
        &mut timeline,
        &[
            event,
            TimelineSelectId::Key(NUMERIC, a.into()),
            TimelineSelectId::Key(NUMERIC, b.into()),
        ],
    );
    assert_eq!(
        key(&mut timeline, KeyCode::End, false),
        TimelineKeyOutcome::Playhead(2.0)
    );
    assert_eq!(
        key(&mut timeline, character("f"), false),
        TimelineKeyOutcome::Framed
    );
    let editor = timeline.curve_editor(CURVES, 28.0);
    let [left, bottom] = editor.data_to_screen([1.0, 0.0]);
    let [right, top] = editor.data_to_screen([2.0, 1.0]);
    assert!((left - 24.0).abs() < 1e-9);
    assert!((right - 776.0).abs() < 1e-9);
    assert!((top - 136.0).abs() < 1e-9);
    assert!((bottom - 264.0).abs() < 1e-9);
    assert_eq!(doc.attempts, 0);
}

#[test]
fn curve_frame_reports_handled_when_an_extreme_key_cannot_fit() {
    let extreme = 1.0e24;
    let mut curve = BezierCurve::new(0.0..=10.0, 0.0..=extreme).unwrap();
    let key = curve.add_key([2.0, extreme]).unwrap();
    let initial =
        TimelineSnapshot::new(vec![TimelineTrack::numeric(NUMERIC, "Value", curve)]).unwrap();
    let mut timeline = TimelineController::new(initial);
    select_keys(&mut timeline, &[TimelineSelectId::Key(NUMERIC, key.into())]);
    let axes = (*timeline.time_axis(), *timeline.value_axis());
    let mut doc = Document::default();

    assert_eq!(
        press(
            &mut timeline,
            &mut doc,
            character("f"),
            Modifiers::default(),
            TimelinePane::CurveEditor,
        )
        .unwrap(),
        TimelineKeyOutcome::Handled
    );
    assert_eq!((*timeline.time_axis(), *timeline.value_axis()), axes);
    let [_, y] = timeline
        .curve_editor(CURVES, f64::from(CURVES.height))
        .data_to_screen([2.0, f64::from(extreme)])
        .map(|coordinate| coordinate as f32);
    assert!(y.is_finite() && y < CURVES.y);
    assert_eq!(doc.attempts, 0);
}

#[test]
fn curve_marquee_and_anchor_value_snap_preserve_spacing_and_dual_axis_zoom_anchor() {
    let (snapshot, [a, b, c]) = snapshot();
    let mut timeline = TimelineController::new(snapshot);
    timeline.set_mode(TimelineMode::Split);
    assert!(timeline.set_track_viewport_height(28.0));
    let keys = [a, b, c].map(|id| TimelineSelectId::Key(NUMERIC, id.into()));
    let select = |timeline: &mut TimelineController, marquee: Rect, shift| {
        timeline.select_marquee(
            SeatId::PRIMARY,
            TimelinePane::CurveEditor,
            CURVES,
            marquee,
            Modifiers {
                shift,
                ..Default::default()
            },
        )
    };
    select(&mut timeline, Rect::new(90.0, 160.0, 65.0, 22.0), false);
    assert!(timeline.selection().is_empty());
    select(&mut timeline, Rect::new(90.0, 160.0, 320.0, 22.0), false);
    assert_eq!(timeline.selection().len(), 1);
    assert!(timeline.selection().contains(&keys[1]));
    select(&mut timeline, Rect::new(90.0, 189.0, 25.0, 20.0), true);
    assert_eq!(timeline.selection().len(), 2);
    assert!(timeline.selection().contains(&keys[0]));
    assert!(!timeline.selection().contains(&keys[2]));

    timeline.set_value_snap_mode(ValueSnapMode::Step(0.5));
    let grab = [203.0, 171.0];
    let edit = timeline
        .begin_curve_key_drag(keys[1], grab, CURVES)
        .unwrap();
    assert!(timeline.drag_keys(edit, [grab[0], grab[1] - 11.0]));
    assert_eq!(position(timeline.snapshot(), NUMERIC, a), [1.0, 0.5]);
    assert_eq!(position(timeline.snapshot(), NUMERIC, b), [2.0, 1.5]);
    assert_eq!(position(timeline.snapshot(), NUMERIC, c), [4.0, -1.0]);
    assert!(timeline.drag_keys(edit, grab));
    assert_eq!(position(timeline.snapshot(), NUMERIC, b), [2.0, 1.0]);
    timeline.cancel(edit).unwrap();
    let before = timeline.curve_editor(CURVES, 28.0).screen_to_data(grab);
    assert!(!timeline.zoom_curve_at(CURVES, grab, [2.0, f64::NAN]));
    assert_eq!(
        timeline.curve_editor(CURVES, 28.0).screen_to_data(grab),
        before
    );
    assert!(timeline.zoom_curve_at(CURVES, grab, [2.0, 3.0]));
    let after = timeline.curve_editor(CURVES, 28.0).screen_to_data(grab);
    assert!(
        after
            .into_iter()
            .zip(before)
            .all(|(a, b)| (a - b).abs() < 1e-12)
    );
    assert_eq!(timeline.time_axis().pixels_per_second(), 200.0);
    let editor = timeline.curve_editor(CURVES, 28.0);
    assert!(
        (editor.data_to_screen([before[0], before[1] + 1.0])[1] - (grab[1] - 96.0)).abs() < 1e-12
    );
}
