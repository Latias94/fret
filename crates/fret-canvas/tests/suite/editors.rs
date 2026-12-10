use fret_canvas::{BezierCurve, GradientInterpolation, GradientRamp, TangentMode, TangentSide};
use fret_render::Color;

#[test]
fn curve_numeric_edits_preserve_strict_order_and_stable_ids() {
    let mut curve = BezierCurve::new(0.0..=1.0, -1.0..=1.0).unwrap();
    assert_eq!(curve.sample(f32::NAN), 0.0);
    let right = curve.add_key([1.0, 1.0]).unwrap();
    let left = curve.add_key([0.0, -1.0]).unwrap();
    let middle = curve.add_key([0.5, 0.0]).unwrap();
    assert!(curve.add_key([0.5, -0.5]).is_none());
    assert!(curve.set_key_position(middle, [0.25, -2.0]));
    assert_eq!(curve.keys()[1].position, [0.25, -1.0]);
    assert!(curve.drag_key(middle, [2.0, 0.0]));
    assert_eq!(curve.keys()[1].position, [1.0_f32.next_down(), 0.0]);
    assert_eq!(
        curve.keys().iter().map(|key| key.id).collect::<Vec<_>>(),
        [left, middle, right]
    );
    assert!(!curve.set_key_position(middle, [f32::NAN, 0.0]));
    assert!(curve.delete_key(middle));
    assert!(!curve.delete_key(middle));
    assert_eq!(curve.sample(f32::NEG_INFINITY), -1.0);
    assert_eq!(curve.sample(f32::INFINITY), 1.0);
}

#[test]
fn curve_manual_handles_link_angles_or_move_independently() {
    let mut curve = BezierCurve::new(0.0..=1.0, -10.0..=10.0).unwrap();
    let left = curve.add_key([0.0, 0.0]).unwrap();
    let middle = curve.add_key([0.3, 0.6]).unwrap();
    curve.add_key([1.0, 1.0]).unwrap();
    assert!(!curve.drag_tangent(middle, TangentSide::Out, [0.25, 0.5]));
    assert!(curve.set_tangent_mode(middle, TangentMode::Linked));
    let old = curve.keys()[1].in_tangent;
    assert!(curve.drag_tangent(middle, TangentSide::Out, [0.25, 0.5]));
    let incoming = curve.keys()[1].in_tangent;
    assert!(incoming[0] < 0.0 && incoming[1] < 0.0);
    assert!((incoming[1] / incoming[0] - 2.0).abs() < 1e-12);
    assert!((incoming[0].hypot(incoming[1]) - old[0].hypot(old[1])).abs() < 1e-12);
    assert!(curve.set_tangent_mode(middle, TangentMode::Broken));
    assert!(curve.drag_tangent(middle, TangentSide::Out, [0.25, -0.75]));
    assert_eq!(curve.keys()[1].in_tangent, incoming);
    assert!(curve.set_tangent_mode(left, TangentMode::Broken));
    assert!(curve.drag_tangent(left, TangentSide::In, [-0.1, -1.0]));
    assert!(curve.set_tangent_mode(left, TangentMode::Linked));
    assert!(curve.set_tangent_mode(left, TangentMode::Broken));
    assert!(curve.keys()[0].in_tangent[0] < 0.0);
}

#[test]
fn curve_solves_for_x_and_auto_and_linear_segments_respect_monotonicity() {
    let mut curve = BezierCurve::new(0.0..=1.0, 0.0..=1.0).unwrap();
    let left = curve.add_key([0.0, 0.0]).unwrap();
    let right = curve.add_key([1.0, 1.0]).unwrap();
    assert!(curve.set_tangent_mode(left, TangentMode::Broken));
    assert!(curve.set_tangent_mode(right, TangentMode::Broken));
    assert!(curve.drag_tangent(left, TangentSide::Out, [0.0, 0.0]));
    assert!(curve.drag_tangent(right, TangentSide::In, [-1.0, 0.0]));
    assert!((curve.sample(0.125) - 0.5).abs() < 1e-6);
    assert!(curve.drag_tangent(left, TangentSide::Out, [1e12, 0.0]));
    assert!(curve.drag_tangent(right, TangentSide::In, [-1e12, 0.0]));
    let segment = curve.segment(left).unwrap();
    assert!(segment.windows(2).all(|pair| pair[0][0] <= pair[1][0]));

    let center = curve.add_key([0.2, 0.7]).unwrap();
    for id in [left, center, right] {
        assert!(curve.set_tangent_mode(id, TangentMode::Linear));
    }
    assert!((curve.sample(0.1) - 0.35).abs() < 1e-6);
    assert!((curve.sample(0.6) - 0.85).abs() < 1e-6);
    for id in [left, center, right] {
        assert!(curve.set_tangent_mode(id, TangentMode::Auto));
    }
    let mut previous = 0.0;
    for step in 0..=1000 {
        let value = curve.sample(step as f32 / 1000.0);
        assert!((previous..=1.0).contains(&value));
        previous = value;
    }
}

#[test]
fn curve_samples_tiny_distances_from_either_endpoint() {
    for far in [1e30_f32, -1e30] {
        let range = far.min(0.0)..=far.max(0.0);
        let mut curve = BezierCurve::new(range.clone(), range).unwrap();
        curve.add_key([0.0, 0.0]).unwrap();
        curve.add_key([far, far]).unwrap();
        let near = 1e-30_f32.copysign(far);
        assert!((curve.sample(near) / near - 1.0).abs() < 1e-6);
    }
}

#[test]
fn curve_cancel_restores_keys_modes_and_handles_without_recycling_ids() {
    let mut curve = BezierCurve::new(0.0..=1.0, -1.0..=1.0).unwrap();
    let key = curve.add_key([0.0, -1.0]).unwrap();
    let end = curve.add_key([1.0, 1.0]).unwrap();
    let before = curve.snapshot();
    assert!(curve.begin_gesture());
    assert!(!curve.begin_gesture());
    assert!(curve.set_tangent_mode(key, TangentMode::Broken));
    assert!(curve.drag_tangent(key, TangentSide::Out, [0.25, -2.0]));
    assert!(curve.delete_key(end));
    let cancelled = curve.add_key([0.5, 0.5]).unwrap();
    assert!(curve.cancel_gesture());
    assert_eq!(curve.snapshot(), before);
    assert!(curve.commit_gesture().is_none());
    let later = curve.add_key([0.5, 0.5]).unwrap();
    assert_ne!(cancelled, later);
    assert!(curve.begin_gesture());
    assert!(curve.commit_gesture().is_none());
}

#[test]
fn gradient_samples_linear_oklab_and_step_with_defined_alpha_and_hard_edges() {
    let mut ramp = GradientRamp::new(Color::BLACK, Color::WHITE).unwrap();
    assert_eq!(ramp.sample(0.5), Color::from_linear(0.5, 0.5, 0.5, 1.0));
    ramp.set_interpolation(GradientInterpolation::Oklab);
    let gray = ramp.sample(0.5);
    for channel in [gray.r, gray.g, gray.b] {
        assert!((channel - 0.125).abs() < 1e-6);
    }
    assert_eq!(gray.a, 1.0);
    let [left, right] = [ramp.stops()[0].id, ramp.stops()[1].id];
    let clear_red = Color::from_linear(1.0, 0.0, 0.0, 0.0);
    let hdr = Color::from_linear(2.0, 0.5, 0.25, 0.4);
    assert!(ramp.set_color(left, clear_red));
    assert!(ramp.set_color(right, hdr));
    assert_eq!(ramp.sample(0.5), Color { a: 0.2, ..hdr });
    ramp.set_interpolation(GradientInterpolation::LinearRgb);
    assert_eq!(ramp.sample(0.5), Color { a: 0.2, ..hdr });
    assert_eq!(ramp.sample(1.0), hdr);
    let sampled = ramp.sample(0.5);
    let middle = ramp.add_stop(0.5).unwrap();
    assert_eq!(ramp.stops()[1].color, sampled);
    let coincident = ramp.add_stop(0.5).unwrap();
    assert!(ramp.set_color(coincident, Color::WHITE));
    ramp.set_interpolation(GradientInterpolation::Step);
    assert_eq!(ramp.sample(f32::NAN), clear_red);
    assert_eq!(ramp.sample(0.49), clear_red);
    assert_eq!(ramp.sample(0.5), Color::WHITE);
    assert_eq!(ramp.sample(0.99), Color::WHITE);
    assert_eq!(ramp.sample(1.0), hdr);
    assert!(ramp.delete_stop(middle));
    assert!(ramp.delete_stop(coincident));
    assert!(!ramp.delete_stop(right));
}

#[test]
fn gradient_commits_one_transaction_and_undoes_crossing_color_and_precision_edits() {
    let mut ramp = GradientRamp::new(Color::BLACK, Color::WHITE).unwrap();
    let dragged = ramp.add_stop(0.2).unwrap();
    let neighbor = ramp.add_stop(0.6).unwrap();
    let original = ramp.snapshot();
    let hdr = Color::from_linear(2.0, 0.5, 0.25, 0.4);
    assert!(ramp.begin_gesture());
    assert!(!ramp.begin_gesture());
    assert!(ramp.set_offset(dragged, 0.5));
    assert!(ramp.set_offset_snapped(dragged, 0.733, 0.01));
    assert!(ramp.set_color(dragged, hdr));
    ramp.set_interpolation(GradientInterpolation::Oklab);
    assert_eq!(ramp.stops()[1].id, neighbor);
    let stop = ramp.stops()[2];
    assert_eq!((stop.id, stop.color), (dragged, hdr));
    assert!((stop.offset - 0.73).abs() < 1e-6);
    let edit = ramp.commit_gesture().unwrap();
    assert!(ramp.commit_gesture().is_none());
    assert_eq!(edit.before, original);
    assert_eq!(edit.after, ramp.snapshot());
    ramp.restore(&edit.before);
    assert_eq!(ramp.stops()[1].id, dragged);
    ramp.restore(&edit.after);
    assert_eq!(ramp.stops()[2], stop);

    assert!(ramp.begin_gesture());
    let temporary = ramp.add_stop(0.7).unwrap();
    assert!(ramp.set_offset(dragged, 0.1));
    assert!(ramp.set_color(dragged, Color::WHITE));
    ramp.set_interpolation(GradientInterpolation::Step);
    assert!(ramp.cancel_gesture());
    assert_eq!(ramp.snapshot(), edit.after);
    assert!(ramp.commit_gesture().is_none());
    assert_ne!(ramp.add_stop(0.7).unwrap(), temporary);
}
