use fret_core::{
    EditPhase, KeyCode, Modifiers, SeatId, TransactionId, TransactionSink, UiValue, layout::Length,
};
use fret_data::DataStore;
use fret_render::Rect;
use fret_timeline::{
    LoopRegion, MarkerId, RulerLabel, TimeAxisTransform, TimeRange, TimeRangeBar, TimeRangePart,
    TimeSnapMode, TimelineCancel, TimelineController, TimelineDirection, TimelineEdit,
    TimelineError, TimelineKeyInput, TimelineKeyOutcome, TimelineMarker, TimelineMount,
    TimelinePane, TimelineSnapshot, TimelineTransaction, TransportGesture, TransportTarget,
};

const PANE: Rect = Rect::new(100.0, 20.0, 400.0, 100.0);

#[derive(Debug)]
struct Host {
    snapshot: TimelineSnapshot,
    undo: Vec<TimelineTransaction>,
    attempts: usize,
    reject: bool,
}

impl Host {
    fn new(snapshot: TimelineSnapshot) -> Self {
        Self {
            snapshot,
            undo: Vec::new(),
            attempts: 0,
            reject: false,
        }
    }
}

impl TransactionSink<TimelineTransaction> for Host {
    type Receipt = TransactionId;
    type Rejection = &'static str;

    fn apply(&mut self, edit: TimelineTransaction) -> Result<Self::Receipt, Self::Rejection> {
        self.attempts += 1;
        if self.reject {
            return Err("rejected");
        }
        self.snapshot
            .apply_transaction(&edit, TimelineDirection::Forward)
            .map_err(|_| "conflict")?;
        let id = edit.id;
        self.undo.push(edit);
        Ok(id)
    }
}

fn empty() -> TimelineSnapshot {
    TimelineSnapshot::new(Vec::new()).unwrap()
}

fn assert_window(timeline: &TimelineController, start: f64, end: f64) {
    let time = timeline.time_axis().visible_time(100.0..500.0).unwrap();
    assert!((time.start() - start).abs() < 1e-12);
    assert!((time.end() - end).abs() < 1e-12);
}

#[test]
fn range_bar_routes_pan_and_both_zoom_handles_from_begin_geometry() {
    let mut timeline = TimelineController::new(empty());
    let mut host = Host::new(empty());
    *timeline.time_axis_mut() = TimeAxisTransform::new(1.0, 100.0);
    let bar = 500.0..700.0;
    let domain = TimeRange::new(0.0, 20.0).unwrap();
    assert!(TimeRangeBar::new(domain, 0.0).is_none());
    timeline
        .set_time_range_bar(TimeRangeBar::new(domain, 1.0))
        .unwrap();
    let view = timeline.time_range_bar_view(PANE).unwrap();
    assert_eq!(view.fractions, [0.1, 0.3]);
    for (x, part) in [
        (520.0, TimeRangePart::Start),
        (540.0, TimeRangePart::Pan),
        (560.0, TimeRangePart::End),
    ] {
        assert_eq!(view.hit_test(bar.clone(), x, 4.0), Some(part));
    }
    assert_eq!(view.hit_test(bar.clone(), 650.0, 4.0), None);
    let pan = timeline
        .begin_range_drag(TimeRangePart::Pan, PANE, bar.clone(), 540.0)
        .unwrap();
    assert_eq!(pan.target, TransportTarget::RangeBar(TimeRangePart::Pan));
    assert_eq!(pan.phase, EditPhase::Begin);
    assert_eq!(timeline.set_time_range_bar(None), Err(TimelineError::Busy));
    assert!(
        timeline
            .drag_transport(TransactionId::allocate(), 560.0)
            .is_none()
    );
    let live = timeline.drag_transport(pan.id, 560.0).unwrap();
    assert_eq!(
        live,
        TransportGesture {
            phase: EditPhase::Live,
            ..pan
        }
    );
    assert_window(&timeline, 4.0, 8.0);
    timeline.drag_transport(pan.id, 990.0).unwrap();
    assert_window(&timeline, 16.0, 20.0);
    timeline.drag_transport(pan.id, 560.0).unwrap();
    assert_window(&timeline, 4.0, 8.0);
    let commit = timeline
        .commit_transport(pan.id, &mut host)
        .unwrap()
        .unwrap();
    assert_eq!(
        (commit.gesture.phase, commit.gesture.id, commit.receipt),
        (EditPhase::Commit, pan.id, None)
    );
    assert!(
        timeline
            .commit_transport(pan.id, &mut host)
            .unwrap()
            .is_none()
    );

    let start = timeline
        .begin_range_drag(TimeRangePart::Start, PANE, bar.clone(), 540.0)
        .unwrap();
    timeline.drag_transport(start.id, 555.0).unwrap();
    assert_window(&timeline, 5.5, 8.0);
    assert_eq!(
        timeline.cancel(start.id),
        Some(TimelineCancel::Transport(TransportGesture {
            phase: EditPhase::Cancel,
            ..start
        }))
    );
    assert_window(&timeline, 4.0, 8.0);
    let end = timeline
        .begin_range_drag(TimeRangePart::End, PANE, bar, 580.0)
        .unwrap();
    timeline.drag_transport(end.id, 510.0).unwrap();
    assert_window(&timeline, 4.0, 5.0);
    assert_eq!(timeline.transport_gesture().unwrap().phase, EditPhase::Live);
    timeline
        .commit_transport(end.id, &mut host)
        .unwrap()
        .unwrap();
    let axis = TimeAxisTransform::new(3.25, 123.456);
    *timeline.time_axis_mut() = axis;
    let window = axis.visible_time(100.0..500.0).unwrap();
    let pan = timeline
        .begin_range_drag(TimeRangePart::Pan, PANE, 500.0..700.0, 560.0)
        .unwrap();
    timeline.drag_transport(pan.id, 580.0).unwrap();
    assert_window(&timeline, window.start() + 2.0, window.end() + 2.0);
    assert_eq!(
        timeline.time_axis().pixels_per_second(),
        axis.pixels_per_second()
    );
    timeline
        .commit_transport(pan.id, &mut host)
        .unwrap()
        .unwrap();
    assert_eq!(host.attempts, 0);
}

#[test]
fn loop_region_clamps_seeks_wraps_preview_and_settles_pointer_edits() {
    let region = LoopRegion {
        start: 2.0,
        end: 4.0,
        enabled: true,
    };
    let mut timeline = TimelineController::new(empty());
    let mut host = Host::new(empty());
    timeline.set_snap_mode(TimeSnapMode::Seconds(0.25));
    assert!(
        timeline
            .set_loop_region(Some(region), &mut host)
            .unwrap()
            .is_some()
    );
    assert_eq!(timeline.playhead(), 2.0);
    assert!(timeline.set_playhead(6.0));
    assert_eq!(timeline.playhead(), 4.0);
    for (time, expected) in [(4.0, 2.0), (10.5, 2.5), (-0.5, 3.5)] {
        assert!(timeline.preview_playback(time));
        assert_eq!(timeline.playhead(), expected);
    }
    let scrub = timeline.begin_scrub(160.0).unwrap();
    assert_eq!(scrub.time_secs, 2.0);
    assert_eq!(timeline.scrub_to(scrub.id, 460.0).unwrap().time_secs, 4.0);
    assert!(timeline.commit_scrub(scrub.id).is_some());
    let draft = timeline
        .begin_loop_drag(TimeRangePart::Start, 200.0)
        .unwrap();
    timeline.drag_transport(draft.id, 251.0).unwrap();
    assert_eq!(
        timeline.loop_region_view(PANE).unwrap().screen,
        [250.0, 400.0]
    );
    assert!(!timeline.preview_playback(3.0));
    host.reject = true;
    assert_eq!(
        timeline.commit_transport(draft.id, &mut host),
        Err("rejected")
    );
    assert_eq!(
        timeline.transport_gesture().unwrap().phase,
        EditPhase::Cancel
    );
    assert_eq!(timeline.snapshot().loop_region(), Some(region));
    assert_eq!(timeline.playhead(), 4.0);
    assert_eq!(host.undo.len(), 1);

    host.reject = false;
    let edit = timeline.begin_loop_drag(TimeRangePart::End, 400.0).unwrap();
    timeline.drag_transport(edit.id, 530.0).unwrap();
    let view = timeline.loop_region_view(PANE).unwrap();
    assert_eq!((view.screen, view.handles), ([200.0, 500.0], [true, false]));
    assert_eq!(view.region.end, 5.25);
    let commit = timeline
        .commit_transport(edit.id, &mut host)
        .unwrap()
        .unwrap();
    assert_eq!(commit.receipt, Some(edit.id));
    assert_eq!(host.undo.len(), 2);
    assert_eq!(host.snapshot.loop_region(), Some(view.region));
    for (direction, expected) in [
        (TimelineDirection::Reverse, region),
        (TimelineDirection::Forward, view.region),
    ] {
        timeline
            .apply_transaction(&host.undo[1], direction)
            .unwrap();
        assert_eq!(timeline.snapshot().loop_region(), Some(expected));
    }
    timeline
        .set_loop_region(
            Some(LoopRegion {
                enabled: false,
                ..view.region
            }),
            &mut host,
        )
        .unwrap()
        .unwrap();
    assert!(timeline.preview_playback(9.0));
    assert_eq!(timeline.playhead(), 9.0);
    assert!(timeline.set_loop_region(None, &mut host).unwrap().is_some());
    assert!(timeline.loop_region_view(PANE).is_none());
}

fn marker(id: u64, time: f64, label: &str) -> TimelineMarker {
    TimelineMarker {
        id: MarkerId(id),
        time,
        label: label.into(),
    }
}

#[test]
fn transport_drags_ignore_escape_from_another_seat() {
    let owner = SeatId(1);
    let other = SeatId::PRIMARY;
    let region = LoopRegion {
        start: 2.0,
        end: 4.0,
        enabled: true,
    };
    let initial = empty()
        .with_loop_region(region)
        .unwrap()
        .with_markers([marker(7, 2.0, "Cue")])
        .unwrap();
    let mut timeline = TimelineController::new(initial);
    let mut host = Host::new(empty());
    timeline
        .set_time_range_bar(TimeRangeBar::new(TimeRange::new(0.0, 10.0).unwrap(), 1.0))
        .unwrap();

    let mut escape = |timeline: &mut TimelineController, seat| {
        timeline
            .handle_key(
                TimelineKeyInput {
                    key: &KeyCode::Escape,
                    modifiers: Modifiers::default(),
                    seat,
                    pane: TimelinePane::DopeSheet,
                    bounds: PANE,
                },
                &mut host,
            )
            .unwrap()
    };
    let cancelled = |gesture| {
        TimelineKeyOutcome::Cancelled(TimelineCancel::Transport(TransportGesture {
            phase: EditPhase::Cancel,
            ..gesture
        }))
    };

    let pan = timeline
        .begin_range_drag_for_seat(owner, TimeRangePart::Pan, PANE, 500.0..700.0, 540.0)
        .unwrap();
    let live = timeline.drag_transport(pan.id, 560.0).unwrap();
    assert_eq!(escape(&mut timeline, other), TimelineKeyOutcome::Ignored);
    assert_eq!(timeline.transport_gesture(), Some(live));
    assert_window(&timeline, 2.0, 6.0);
    assert_eq!(escape(&mut timeline, owner), cancelled(pan));
    assert_window(&timeline, 1.0, 5.0);

    let start = timeline
        .begin_loop_drag_for_seat(owner, TimeRangePart::Start, 200.0)
        .unwrap();
    let live = timeline.drag_transport(start.id, 250.0).unwrap();
    assert_eq!(escape(&mut timeline, other), TimelineKeyOutcome::Ignored);
    assert_eq!(timeline.transport_gesture(), Some(live));
    assert_eq!(timeline.snapshot().loop_region().unwrap().start, 2.5);
    assert_eq!(timeline.playhead(), 2.5);
    assert_eq!(escape(&mut timeline, owner), cancelled(start));
    assert_eq!(timeline.snapshot().loop_region(), Some(region));
    assert_eq!(timeline.playhead(), 2.0);

    let id = MarkerId(7);
    let drag = timeline
        .begin_marker_drag_for_seat(owner, id, 200.0)
        .unwrap();
    let live = timeline.drag_transport(drag.id, 275.0).unwrap();
    assert_eq!(escape(&mut timeline, other), TimelineKeyOutcome::Ignored);
    assert_eq!(timeline.transport_gesture(), Some(live));
    assert_eq!(timeline.snapshot().marker(id).unwrap().time, 2.75);
    assert_eq!(escape(&mut timeline, owner), cancelled(drag));
    assert_eq!(timeline.snapshot().marker(id).unwrap().time, 2.0);
    assert_eq!(timeline.active_transaction(), None);
    assert_eq!(host.attempts, 0);
}

#[test]
fn marker_gestures_and_edits_publish_keyed_views_and_preserve_identity_through_replay() {
    let high_id = MarkerId(u64::MAX);
    let high_id_text = high_id.0.to_string();
    let source = || {
        empty()
            .with_markers([
                marker(high_id.0, 2.0, "Punch"),
                marker(2, 2.0, "Cue"),
                marker(3, 6.0, "Outside"),
            ])
            .unwrap()
    };
    let mut timeline = TimelineController::new(source());
    let mut host = Host::new(source());
    let mut store = DataStore::new();
    let mount = TimelineMount::new(&mut store, "timeline", RulerLabel::Timecode);
    timeline
        .set_time_range_bar(TimeRangeBar::new(TimeRange::new(0.0, 10.0).unwrap(), 1.0))
        .unwrap();
    timeline
        .set_loop_region(
            Some(LoopRegion {
                start: 0.0,
                end: 3.0,
                enabled: false,
            }),
            &mut host,
        )
        .unwrap();
    assert!(mount.publish(&timeline, &mut store, PANE));
    let get =
        |store: &DataStore, name: &str| store.get(store.find_path(name).unwrap()).unwrap().clone();
    let range = get(&store, "timeline.range_bar");
    assert_eq!(
        range.as_object().unwrap()["start_fraction"].as_f64(),
        Some(0.1)
    );
    let region = get(&store, "timeline.loop_region");
    assert_eq!(
        region.as_object().unwrap()["start_x"].as_length(),
        Some(Length::Px(0.0))
    );
    assert_eq!(
        region.as_object().unwrap()["start_handle"],
        UiValue::Bool(false)
    );
    let marker_rows = |store: &DataStore| get(store, "timeline.markers");
    let rows = marker_rows(&store);
    let rows = rows.as_list().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].as_object().unwrap()["id"].as_str(), Some("2"));
    assert_eq!(
        rows[1].as_object().unwrap()["id"].as_str(),
        Some(high_id_text.as_str())
    );
    assert_eq!(
        rows[1].as_object().unwrap()["x"].as_length(),
        Some(Length::Px(100.0))
    );
    assert!(!mount.publish(&timeline, &mut store, PANE));
    assert_eq!(timeline.hit_marker(PANE, 201.0, 4.0), Some(MarkerId(2)));
    assert_eq!(timeline.hit_marker(PANE, 420.0, 4.0), None);
    assert_eq!(
        timeline.begin_marker_drag(MarkerId(99), 200.0),
        Err(TimelineError::Uneditable)
    );

    timeline.set_snap_mode(TimeSnapMode::Seconds(0.25));
    let drag = timeline.begin_marker_drag(high_id, 201.0).unwrap();
    assert_eq!(drag.phase, EditPhase::Begin);
    assert_eq!(
        timeline.drag_transport(drag.id, 276.0).unwrap().phase,
        EditPhase::Live
    );
    assert!(mount.publish(&timeline, &mut store, PANE));
    let rows = marker_rows(&store);
    let bar = rows.as_list().unwrap()[1].as_object().unwrap();
    assert_eq!(bar["time"].as_f64(), Some(2.75));
    assert_eq!(bar["x"].as_length(), Some(Length::Px(175.0)));
    assert_eq!(bar["dragging"], UiValue::Bool(true));
    let state = get(&store, "timeline.transport_gesture");
    assert_eq!(state.as_object().unwrap()["phase"].as_str(), Some("Live"));
    assert_eq!(
        state.as_object().unwrap()["marker_id"].as_str(),
        Some(high_id_text.as_str())
    );
    assert_eq!(host.snapshot.marker(high_id).unwrap().time, 2.0);
    host.reject = true;
    assert_eq!(
        timeline.commit_transport(drag.id, &mut host),
        Err("rejected")
    );
    assert!(mount.publish(&timeline, &mut store, PANE));
    let state = get(&store, "timeline.transport_gesture");
    assert_eq!(state.as_object().unwrap()["phase"].as_str(), Some("Cancel"));
    assert_eq!(timeline.snapshot().marker(high_id).unwrap().time, 2.0);

    host.reject = false;
    let drag = timeline.begin_marker_drag(high_id, 200.0).unwrap();
    timeline.drag_transport(drag.id, 350.0).unwrap();
    timeline
        .commit_transport(drag.id, &mut host)
        .unwrap()
        .unwrap();
    let unchanged_label = host.snapshot.marker(high_id).unwrap();
    assert_eq!(unchanged_label.time, 3.5);
    assert_eq!(unchanged_label.label, "Punch");
    assert!(matches!(host.undo[1].edit(), TimelineEdit::EditMarker { id, .. } if *id == high_id));
    timeline
        .set_marker(marker(high_id.0, 3.5, "Punch out"), &mut host)
        .unwrap()
        .unwrap();
    let rename = &host.undo[2];
    timeline
        .apply_transaction(rename, TimelineDirection::Reverse)
        .unwrap();
    assert_eq!(timeline.snapshot().marker(high_id).unwrap().label, "Punch");
    timeline
        .apply_transaction(rename, TimelineDirection::Forward)
        .unwrap();
    assert_eq!(
        timeline.snapshot().marker(high_id).unwrap().label,
        "Punch out"
    );
    timeline.remove_marker(high_id, &mut host).unwrap().unwrap();
    assert!(timeline.snapshot().marker(high_id).is_none());
    timeline
        .apply_transaction(&host.undo[3], TimelineDirection::Reverse)
        .unwrap();
    assert_eq!(
        timeline.snapshot().marker(high_id),
        Some(&marker(high_id.0, 3.5, "Punch out"))
    );
    timeline
        .set_marker(marker(9, 4.0, "New"), &mut host)
        .unwrap()
        .unwrap();
    assert_eq!(
        timeline.snapshot().marker(MarkerId(9)),
        host.snapshot.marker(MarkerId(9))
    );
}
