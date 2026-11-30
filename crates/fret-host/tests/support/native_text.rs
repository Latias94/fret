use super::{CaretClock, HostedSurface, ImeCache, ImeUpdate, SurfaceCoordinates};
use crate::session::{input::surface_input, key::input_modifiers};
use fret_core::input::PointerPhase;
use fret_core::{
    ImePurpose, ImeQuery, InputEvent, NodeKind, NodeStyle, PointerButton, PointerId, UiTree,
    Utf16Range,
};
use fret_render::Rect;
use std::time::{Duration, Instant};
use winit::{keyboard::ModifiersState, window::ImePurpose as WinitIme};

fn editor() -> HostedSurface {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("alpha beta".into()),
        NodeStyle::default().with(|style| style.focusable = true),
    );
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    assert!(ui.text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    ui.layout(SurfaceCoordinates::new([240, 60], 1.0, 1.0).surface());
    ui
}

#[test]
fn native_ime_sends_only_changes_to_the_window() {
    use ImeUpdate::{Allowed, CursorArea, Purpose};
    let mut cache = ImeCache::default();
    let query = ImeQuery {
        node: Default::default(),
        cursor_area: Rect::new(4.0, 8.0, 1.0, 12.0),
        purpose: ImePurpose::Password,
        marked_range_utf16: None,
    };
    let sync = |cache: &mut ImeCache, query, zoom| {
        let mut calls = Vec::new();
        cache.sync(query, zoom, |call| calls.push(call));
        calls
    };

    assert!(sync(&mut cache, None, 1.0).is_empty());
    assert_eq!(
        sync(&mut cache, Some(query.clone()), 1.0),
        [
            Purpose(WinitIme::Password),
            Allowed(true),
            CursorArea([4.0, 8.0, 1.0, 12.0]),
        ]
    );
    assert!(sync(&mut cache, Some(query.clone()), 1.0).is_empty());

    let query = ImeQuery {
        purpose: ImePurpose::Normal,
        ..query
    };
    assert_eq!(
        sync(&mut cache, Some(query.clone()), 1.0),
        [Purpose(WinitIme::Normal)]
    );
    let zoomed = CursorArea([8.0, 16.0, 2.0, 24.0]);
    assert_eq!(sync(&mut cache, Some(query.clone()), 2.0), [zoomed]);
    assert!(sync(&mut cache, Some(query.clone()), 2.0).is_empty());

    let query = ImeQuery {
        cursor_area: Rect::new(6.0, 8.0, 1.0, 12.0),
        ..query
    };
    let moved = CursorArea([12.0, 16.0, 2.0, 24.0]);
    assert_eq!(sync(&mut cache, Some(query.clone()), 2.0), [moved]);
    assert_eq!(sync(&mut cache, None, 2.0), [Allowed(false)]);
    assert!(sync(&mut cache, None, 2.0).is_empty());
    assert_eq!(
        sync(&mut cache, Some(query.clone()), 2.0),
        [Allowed(true), moved]
    );
    assert!(cache.invalidate_cursor_area());
    assert_eq!(sync(&mut cache, Some(query.clone()), 2.0), [moved]);
    assert!(sync(&mut cache, Some(query), 2.0).is_empty());
}

#[test]
fn native_ime_restores_the_same_candidate_area_after_refocus() {
    let mut ui = editor();
    assert!(ui.tree.set_text_selection_utf16(ui.root, [2, 5]));
    let mut cache = ImeCache::default();
    let mut sync = |ui: &mut HostedSurface| {
        let mut calls = Vec::new();
        let query = ui.tree.ime_query(ui.root, &mut ui.text);
        cache.sync(query, 1.0, |call| calls.push(call));
        calls
    };
    let first = sync(&mut ui);
    assert!(matches!(
        first.as_slice(),
        [ImeUpdate::Allowed(true), ImeUpdate::CursorArea(_)]
    ));

    surface_input(&mut ui, &InputEvent::WindowFocus(false), |_| None);
    assert_eq!(sync(&mut ui), [ImeUpdate::Allowed(false)]);
    assert!(sync(&mut ui).is_empty());
    assert_eq!(
        ui.tree.selected_range_utf16(ui.root),
        Some(Utf16Range::new(2, 5))
    );

    surface_input(&mut ui, &InputEvent::WindowFocus(true), |_| None);
    assert_eq!(sync(&mut ui), first);
}

#[test]
fn native_clock_schedules_only_the_next_caret_change() {
    let mut ui = editor();
    let start = Instant::now();
    let mut clock = CaretClock::new(start);
    let (changed, deadline) = clock.tick_for_wait(&mut ui, start);
    assert!(!changed);
    let first = deadline.unwrap();
    assert!(first > start);

    let redraw = start + (first - start) / 3;
    assert!(!clock.tick(&mut ui, redraw));
    let (changed, deadline) = clock.tick_for_wait(&mut ui, redraw);
    assert!(!changed);
    let deadline = deadline.unwrap();
    assert!(deadline.max(first) - deadline.min(first) < Duration::from_micros(1));

    let wake = first + Duration::from_millis(1);
    let (changed, deadline) = clock.tick_for_wait(&mut ui, wake);
    assert!(changed);
    assert!(deadline.unwrap() > wake);
    assert!(!clock.tick(&mut ui, wake));

    ui.tree.set_reduced_motion(true);
    assert_eq!(clock.tick_for_wait(&mut ui, wake), (false, None));
    ui.tree.set_reduced_motion(false);
    surface_input(&mut ui, &InputEvent::WindowFocus(false), |_| None);
    assert_eq!(
        clock.tick_for_wait(&mut ui, wake + Duration::from_secs(10)),
        (false, None)
    );
}

#[test]
fn native_clock_expires_idle_clicks_and_native_shift_extends_selection() {
    let mut ui = editor();
    let point_for = |ui: &mut HostedSurface, index| {
        let rect = ui
            .tree
            .bounds_for_range_utf16(ui.root, Utf16Range::new(index, index), &mut ui.text)
            .unwrap();
        [rect.x, rect.y + rect.height * 0.5]
    };
    let alpha = point_for(&mut ui, 1);
    let beta = point_for(&mut ui, 7);
    let start = Instant::now();
    let mut clock = CaretClock::new(start);
    let mut click = |ui: &mut HostedSurface, elapsed: Duration, point| {
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            clock.tick(ui, start + elapsed);
            surface_input(ui, &phase.at(PointerId::Mouse, point), |_| None);
        }
        ui.tree.selected_range_utf16(ui.root).unwrap()
    };

    assert_eq!(click(&mut ui, Duration::ZERO, alpha), Utf16Range::new(1, 1));
    assert_eq!(
        click(&mut ui, Duration::from_millis(120), alpha),
        Utf16Range::new(0, 5)
    );
    assert_eq!(
        click(&mut ui, Duration::from_secs(2), alpha),
        Utf16Range::new(1, 1)
    );
    ui.tree
        .set_input_modifiers(input_modifiers(ModifiersState::SHIFT.into()));
    assert_eq!(
        click(&mut ui, Duration::from_secs(3), beta),
        Utf16Range::new(1, 7)
    );
}
