use fret_timeline::{
    FrameRate, MAX_RULER_TICKS, RulerLabel, TimeAxisTransform, TimeRange, TimeSnapMode,
};

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
}

#[test]
fn fit_pan_and_zoom_preserve_the_pointer_time() {
    let mut axis = TimeAxisTransform::default();
    assert!(axis.fit(TimeRange::new(-2.0, 6.0).unwrap(), 40.0..840.0));
    close(axis.time_to_screen(-2.0), 40.0);
    close(axis.time_to_screen(6.0), 840.0);
    let anchor = axis.screen_to_time(310.0);
    assert!(axis.zoom_at(310.0, 2.5));
    close(axis.time_to_screen(anchor), 310.0);
    assert!(axis.pan_by(75.0));
    close(axis.time_to_screen(anchor), 385.0);
    assert!(!axis.zoom_at(f64::NAN, 3.0));
    assert!(axis.zoom_at(310.0, f64::MAX));
    assert!(axis.pan_by(f64::MAX));
    assert!(axis.pixels_per_second().is_finite());
    assert!(axis.screen_to_time(310.0).is_finite());
    assert_eq!(TimeRange::new(3.0, 2.0), None);
}

#[test]
fn fit_keeps_late_microsecond_ranges_visible_at_the_numeric_pan_limit() {
    let mut axis = TimeAxisTransform::default();
    let screen = 118.0..918.0;
    for (start, end) in [
        (604_800.0, 604_800.000_001),
        (-604_800.000_001, -604_800.0),
        (-604_800.0, -604_800.0),
    ] {
        assert!(axis.fit(TimeRange::new(start, end).unwrap(), screen.clone()));
        assert!(axis.time_to_screen(start) >= screen.start);
        assert!(axis.time_to_screen(end) <= screen.end);
        assert!(axis.pixels_per_second() > 100_000_000.0);
    }
    let before = axis;
    assert!(!axis.fit(TimeRange::new(-1e20, 1e20).unwrap(), screen.clone()));
    assert!(!axis.fit(TimeRange::new(1e22, 1e22).unwrap(), screen));
    assert_eq!(axis, before);
}

#[test]
fn frame_and_seconds_snapping_handle_fractional_rates_and_invalid_steps() {
    close(
        TimeSnapMode::WholeFrames.snap(0.069, FrameRate::Fps24),
        2.0 / 24.0,
    );
    close(
        TimeSnapMode::SubFrame(4).snap(-0.069, FrameRate::Fps24),
        -7.0 / 96.0,
    );
    close(
        TimeSnapMode::Seconds(0.125).snap(1.06, FrameRate::Fps60),
        1.0,
    );
    close(
        TimeSnapMode::WholeFrames.snap(1.0, FrameRate::Custom(23.976)),
        24.0 / 23.976,
    );
    for mode in [
        TimeSnapMode::None,
        TimeSnapMode::SubFrame(0),
        TimeSnapMode::Seconds(f64::NAN),
    ] {
        assert_eq!(mode.snap(1.06, FrameRate::Fps30), 1.06);
    }
}

#[test]
fn ruler_ticks_are_deterministic_frame_aligned_and_bounded() {
    let axis = TimeAxisTransform::new(-1.0, 240.0);
    let ticks = axis.ruler_ticks(0.0..720.0, FrameRate::Fps24, RulerLabel::Timecode);
    assert_eq!(
        ticks,
        axis.ruler_ticks(0.0..720.0, FrameRate::Fps24, RulerLabel::Timecode)
    );
    assert!(
        ticks
            .windows(2)
            .all(|pair| pair[0].screen_x < pair[1].screen_x)
    );
    assert!(
        ticks
            .iter()
            .any(|tick| !tick.major && tick.label.is_empty())
    );
    assert!(
        ticks
            .iter()
            .any(|tick| tick.major && tick.label == "00:00:00")
    );
    for tick in ticks {
        close(tick.time_secs * 24.0, tick.frame as f64);
        close(tick.screen_x, axis.time_to_screen(tick.time_secs));
    }
    let frame_ticks = axis.ruler_ticks(0.0..720.0, FrameRate::Fps24, RulerLabel::Frames);
    assert!(
        frame_ticks
            .iter()
            .any(|tick| tick.major && tick.frame < 0 && tick.label == tick.frame.to_string())
    );
    for scale in [f64::MIN_POSITIVE, f64::MAX] {
        let axis = TimeAxisTransform::new(0.0, scale);
        let ticks = axis.ruler_ticks(0.0..1e12, FrameRate::Fps60, RulerLabel::Frames);
        assert!(ticks.len() <= MAX_RULER_TICKS);
        assert!(ticks.iter().all(|tick| tick.screen_x.is_finite()));
    }
}
