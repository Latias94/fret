use fret_canvas::{BezierCurve, CanvasCmd, GradientRamp, Painter2D, ViewPanner};
use fret_render::{Color, DrawList, Rect};

#[test]
fn a_diagonal_stroke_emits_stock_draw_commands() {
    let mut painter = Painter2D::new();
    painter.push(CanvasCmd::Polyline {
        points: vec![[0.0, 0.0], [6.0, 8.0]],
        stroke_width: 2.0,
        color: Color::BLACK,
        closed: false,
    });
    let mut draw = DrawList::new();
    painter.emit_draw_list(&mut draw, 0.25);
    assert!(!draw.commands().is_empty());
    assert!(draw.is_balanced());
}

#[test]
fn zoom_keeps_the_cursor_over_the_same_data() {
    let mut view = ViewPanner::new(Rect::new(20.0, 30.0, 400.0, 200.0), 0.1, 10.0).unwrap();
    let cursor = [275.0, 80.0];
    let data = view.screen_to_data(cursor);
    assert!(view.zoom_at(cursor, 2.0));
    assert_eq!(view.screen_to_data(cursor), data);
    assert_eq!(view.data_to_screen(data), cursor);
}

#[test]
fn undo_records_all_curve_previews_as_one_edit() {
    let mut curve = BezierCurve::new(0.0..=1.0, 0.0..=1.0).unwrap();
    let key = curve.add_key([0.5, 0.5]).unwrap();
    assert!(curve.begin_gesture());
    assert!(curve.drag_key(key, [0.6, 0.7]));
    assert!(curve.drag_key(key, [0.7, 0.8]));
    let edit = curve.commit_gesture().unwrap();
    assert!(curve.commit_gesture().is_none());
    curve.restore(&edit.before);
    assert_eq!(curve.keys()[0].position, [0.5, 0.5]);
    curve.restore(&edit.after);
    assert_eq!(curve.keys()[0].position, [0.7, 0.8]);
}

#[test]
fn crossing_stops_preserves_identity_and_cancel_restores_order() {
    let mut ramp = GradientRamp::new(Color::BLACK, Color::WHITE).unwrap();
    let first = ramp.add_stop(0.25).unwrap();
    let second = ramp.add_stop(0.5).unwrap();
    let before = ramp.snapshot();
    assert!(ramp.begin_gesture());
    assert!(ramp.set_offset(first, 0.75));
    assert_eq!(ramp.stops()[1].id, second);
    assert_eq!(ramp.stops()[2].id, first);
    assert!(ramp.cancel_gesture());
    assert_eq!(ramp.snapshot(), before);
}
