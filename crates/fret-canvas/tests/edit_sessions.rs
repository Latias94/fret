use fret_canvas::{
    BezierCurve, CurveSnapshot, CurveTransaction, GradientInterpolation, GradientRamp,
    GradientSnapshot, GradientTransaction, TangentMode, TangentSide,
};
use fret_core::TransactionSink;
use fret_render::Color;

#[derive(Debug)]
struct CanvasDocument {
    curve: CurveSnapshot,
    gradient: GradientSnapshot,
    gradient_editable: bool,
    undo: Vec<(CurveSnapshot, GradientSnapshot)>,
}

impl TransactionSink<(CurveTransaction, GradientTransaction)> for CanvasDocument {
    type Receipt = ();
    type Rejection = &'static str;

    fn apply(
        &mut self,
        (curve, gradient): (CurveTransaction, GradientTransaction),
    ) -> Result<(), &'static str> {
        if self.curve != curve.before {
            return Err("curve");
        }
        let staged_curve = curve.after;
        if !self.gradient_editable || self.gradient != gradient.before {
            return Err("gradient");
        }
        self.undo.push((
            std::mem::replace(&mut self.curve, staged_curve),
            std::mem::replace(&mut self.gradient, gradient.after),
        ));
        Ok(())
    }
}

#[test]
fn second_target_rejection_leaves_both_gestures_available_for_retry_or_rollback() {
    for retry in [false, true] {
        let mut curve = BezierCurve::new(0.0..=1.0, -1.0..=1.0).unwrap();
        let key = curve.add_key([0.0, -0.5]).unwrap();
        curve.add_key([1.0, 0.5]).unwrap();
        let mut gradient = GradientRamp::new(Color::BLACK, Color::WHITE).unwrap();
        let stop = gradient.add_stop(0.3).unwrap();
        let baseline = (curve.snapshot(), gradient.snapshot());
        let mut document = CanvasDocument {
            curve: baseline.0.clone(),
            gradient: baseline.1.clone(),
            gradient_editable: false,
            undo: Vec::new(),
        };

        assert!(curve.begin_gesture());
        assert!(gradient.begin_gesture());
        assert!(curve.pending_transaction().is_none());
        assert!(gradient.pending_transaction().is_none());
        assert!(curve.drag_key(key, [0.2, 0.0]));
        assert!(gradient.set_offset(stop, 0.55));
        assert!(curve.set_tangent_mode(key, TangentMode::Broken));
        assert!(curve.drag_tangent(key, TangentSide::Out, [0.3, -0.4]));
        assert!(gradient.set_color(stop, Color::from_linear(2.0, 0.5, 0.25, 0.4)));
        gradient.set_interpolation(GradientInterpolation::Oklab);

        let preview = (
            curve.pending_transaction().unwrap(),
            gradient.pending_transaction().unwrap(),
        );
        assert_eq!(preview.0.before, baseline.0);
        assert_eq!(preview.1.before, baseline.1);
        assert_eq!(document.apply(preview.clone()), Err("gradient"));
        assert_eq!(document.curve, baseline.0);
        assert_eq!(document.gradient, baseline.1);
        assert!(document.undo.is_empty());
        assert_eq!(curve.session_baseline(), Some(&baseline.0));
        assert_eq!(gradient.session_baseline(), Some(&baseline.1));
        assert_eq!(curve.pending_transaction(), Some(preview.0.clone()));
        assert_eq!(gradient.pending_transaction(), Some(preview.1.clone()));

        if retry {
            document.gradient_editable = true;
            assert_eq!(document.apply(preview), Ok(()));
            assert!(curve.finalize_gesture());
            assert!(gradient.finalize_gesture());
            assert_eq!(document.curve, curve.snapshot());
            assert_eq!(document.gradient, gradient.snapshot());
            assert_eq!(document.undo, [baseline]);
        } else {
            assert!(curve.rollback_gesture());
            assert!(gradient.rollback_gesture());
            assert_eq!((curve.snapshot(), gradient.snapshot()), baseline);
            assert!(document.undo.is_empty());
        }
        assert!(curve.session_baseline().is_none());
        assert!(gradient.session_baseline().is_none());
        assert!(curve.commit_gesture().is_none());
        assert!(gradient.commit_gesture().is_none());
    }
}

#[test]
fn curve_replay_keeps_keys_and_handles_and_accepts_duplicate_delivery() {
    let mut curve = BezierCurve::new(0.0..=1.0, -1.0..=1.0).unwrap();
    let start = curve.add_key([0.0, 0.0]).unwrap();
    curve.add_key([1.0, 1.0]).unwrap();
    assert!(curve.begin_gesture());
    let added = curve.add_key([0.5, 0.25]).unwrap();
    assert!(curve.set_tangent_mode(start, TangentMode::Broken));
    assert!(curve.drag_tangent(start, TangentSide::Out, [0.25, 0.5]));
    let edit = curve.commit_gesture().unwrap();

    let mut replica = BezierCurve::new(0.0..=1.0, -1.0..=1.0).unwrap();
    let empty = replica.snapshot();
    assert!(!replica.replay_transaction(&edit));
    assert_eq!(replica.snapshot(), empty);
    replica.restore(&edit.before);
    assert!(replica.begin_gesture());
    assert!(!replica.replay_transaction(&edit));
    assert!(replica.cancel_gesture());
    for _ in 0..2 {
        assert!(replica.replay_transaction(&edit));
        assert_eq!(replica.snapshot(), edit.after);
    }
    assert_ne!(replica.add_key([0.75, 0.75]).unwrap(), added);
}

#[test]
fn gradient_replay_keeps_stop_identity_color_and_interpolation() {
    let mut gradient = GradientRamp::new(Color::BLACK, Color::WHITE).unwrap();
    assert!(gradient.begin_gesture());
    let added = gradient.add_stop(0.7).unwrap();
    assert!(gradient.set_offset(added, 0.4));
    assert!(gradient.set_color(added, Color::from_linear(2.0, 0.5, 0.25, 0.4)));
    gradient.set_interpolation(GradientInterpolation::Step);
    let edit = gradient.commit_gesture().unwrap();

    let mut replica = GradientRamp::new(Color::BLACK, Color::WHITE).unwrap();
    assert_eq!(replica.snapshot(), edit.before);
    for _ in 0..2 {
        assert!(replica.replay_transaction(&edit));
        assert_eq!(replica.snapshot(), edit.after);
    }
    assert_ne!(replica.add_stop(0.5).unwrap(), added);
    let branched = replica.snapshot();
    assert!(!replica.replay_transaction(&edit));
    assert_eq!(replica.snapshot(), branched);
}
