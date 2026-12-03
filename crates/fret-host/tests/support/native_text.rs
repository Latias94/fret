use super::{CaretClock, HostedSurface, ImeCache, ImeUpdate, SurfaceCoordinates};
use crate::session::{input::surface_input, key::input_modifiers};
use fret_core::input::PointerPhase;
use fret_core::text::TextLayoutCache;
use fret_core::{
    ImePurpose, ImeQuery, InputEvent, NodeKind, NodeStyle, PointerButton, PointerId, UiTree,
    Utf16Range,
};
use fret_render::Rect;
use std::time::{Duration, Instant};
use winit::{keyboard::ModifiersState, window::ImePurpose as WinitIme};

fn editor() -> (HostedSurface, TextLayoutCache) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("alpha beta".into()),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    ui.layout(
        SurfaceCoordinates::new([240, 60], 1.0, 1.0).surface(),
        &mut text,
    );
    (ui, text)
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
    let (mut ui, mut text) = editor();
    assert!(ui.tree.set_text_selection_utf16(ui.root, [2, 5]));
    let mut cache = ImeCache::default();
    let mut sync = |ui: &HostedSurface| {
        let mut calls = Vec::new();
        let query = ui.tree.ime_query(ui.root, &mut text);
        cache.sync(query, 1.0, |call| calls.push(call));
        calls
    };
    let first = sync(&ui);
    assert!(matches!(
        first.as_slice(),
        [ImeUpdate::Allowed(true), ImeUpdate::CursorArea(_)]
    ));

    surface_input(&mut ui, &InputEvent::WindowFocus(false), |_| None);
    assert_eq!(sync(&ui), [ImeUpdate::Allowed(false)]);
    assert!(sync(&ui).is_empty());
    assert_eq!(
        ui.tree.selected_range_utf16(ui.root),
        Some(Utf16Range::new(2, 5))
    );

    surface_input(&mut ui, &InputEvent::WindowFocus(true), |_| None);
    assert_eq!(sync(&ui), first);
}

#[test]
fn native_transfer_releases_ime_and_restores_preedit_selection_and_candidate_area() {
    use crate::dock::{
        Dockspace, HandoffPolicy, HostWindowId, PresentationReceipt, SurfaceId, SurfaceMoveReceipt,
    };
    use crate::session::input::ime_input;
    use fret_core::{CommitPolicy, PathId, UiScalePolicy, UiScaleSnap, WriteBinding};
    use fret_data::frame::SurfaceFrameInput;
    use winit::event::Ime;

    struct App;
    impl crate::session::HostApp for App {}

    let surface = SurfaceId::ROOT;
    let [docked, floating] = [HostWindowId::PRIMARY, HostWindowId(2)];
    let mut dock = Dockspace::default();
    assert!(dock.register(surface, docked));
    let (mut ui, mut text) = editor();
    let node = ui.root;
    assert!(
        text.register_font_bytes(include_bytes!(
            "../../../fret-wgpu/tests/fixtures/atlas_cjk.otf"
        )) > 0
    );
    ui.tree.set_write_bindings(
        node,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(1),
                commit: CommitPolicy::Enter,
            },
        )],
    );
    let dispatch = |ui: &mut HostedSurface, event| surface_input(ui, &event, |_| None);
    assert!(dispatch(&mut ui, InputEvent::TextCommit(" draft".into())).consumed);
    assert!(ui.tree.set_text_selection_utf16(node, [5, 0]));
    let preedit = Ime::Preedit("中午".into(), Some((3, 6)));
    assert!(dispatch(&mut ui, ime_input(preedit.clone()).unwrap()).consumed);
    let verify_edit = |ui: &HostedSurface| {
        assert_eq!(ui.tree.focused(), Some(node));
        assert!(ui.tree.is_text_editing(node));
        assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "中午 beta draft");
        assert_eq!(
            ui.tree.selected_range_utf16(node),
            Some(Utf16Range::new(1, 2))
        );
        assert_eq!(
            ui.tree.marked_range_utf16(node),
            Some(Utf16Range::new(0, 2))
        );
        assert!(ui.tree.pending_actions().is_empty());
    };
    verify_edit(&ui);

    let coordinates = [
        SurfaceCoordinates::new([240, 60], 1.0, 1.0),
        SurfaceCoordinates::new([520, 340], 2.0, 0.75).with_policy(
            UiScalePolicy::ContainAspect {
                reference: [260.0, 120.0],
            },
            UiScaleSnap::Continuous,
        ),
    ];
    let sync = |ui: &HostedSurface, cache: &mut ImeCache, coords, text: &mut TextLayoutCache| {
        let mut calls = Vec::new();
        cache.sync_for_window(ui.tree.ime_query(node, text), coords, |event| {
            calls.push(event)
        });
        calls
    };
    let mut caches = [ImeCache::default(), ImeCache::default()];
    assert!(matches!(
        sync(&ui, &mut caches[0], coordinates[0], &mut text).as_slice(),
        [ImeUpdate::Allowed(true), ImeUpdate::CursorArea(_)]
    ));
    assert!(!caches[0].accepts_event(&Ime::Enabled));
    assert!(caches[0].accepts_event(&preedit));

    let mut initial_tree_id = ui.tree_id;
    for (from, to, destination, scale, [x, y]) in [
        (0, 1, floating, 0.75, [32.5, 40.0]),
        (1, 0, docked, 1.0, [0.0, 0.0]),
    ] {
        let source = dock.window(surface).unwrap();
        let ticket = dock.begin_presentation(surface, destination).unwrap();
        assert!(dock.transferring_from(source, surface));
        assert!(
            caches[from]
                .input_event(Ime::Preedit(String::new(), None), true)
                .is_none()
        );
        verify_edit(&ui);

        let (_, handoffs) = dock
            .acknowledge_with_handoffs(ticket, PresentationReceipt::Presented(destination))
            .unwrap();
        assert_eq!(
            handoffs,
            [SurfaceMoveReceipt {
                surface,
                source,
                target: destination,
                policy: HandoffPolicy::TransferComposition,
            }]
        );
        let mut source_updates = Vec::new();
        caches[from].sync_for_window(None, coordinates[from], |event| source_updates.push(event));
        assert_eq!(source_updates, [ImeUpdate::Allowed(false)]);
        assert!(!caches[from].accepts_event(&Ime::Disabled));
        assert!(!caches[from].accepts_event(&Ime::Commit("late".into())));
        ui.suspend_for_transfer();
        assert_ne!(ui.tree_id, initial_tree_id);
        initial_tree_id = ui.tree_id;
        assert_eq!(dock.window(surface), Some(destination));
        assert!(ui.tree.ime_query(node, &mut text).is_none());
        let mapping = coordinates[to].mapping();
        let input = SurfaceFrameInput::new(node, mapping.into(), mapping.scale(), 0.0)
            .with_mapping(mapping);
        ui.layout_with_app(surface, input, &mut text, &mut App);
        dispatch(&mut ui, InputEvent::WindowFocus(true));
        verify_edit(&ui);

        let rect = ui.tree.ime_query(node, &mut text).unwrap().cursor_area;
        assert!(rect.width > 0.0 && rect.height > 0.0);
        let area = ImeUpdate::CursorArea([
            f64::from(rect.x) * scale + x,
            f64::from(rect.y) * scale + y,
            f64::from(rect.width) * scale,
            f64::from(rect.height) * scale,
        ]);
        let calls = sync(&ui, &mut caches[to], coordinates[to], &mut text);
        let [ImeUpdate::Allowed(true), ImeUpdate::CursorArea(actual)] = calls.as_slice() else {
            panic!("destination must enable IME and send a fresh candidate area: {calls:?}");
        };
        let ImeUpdate::CursorArea(expected) = area else {
            unreachable!()
        };
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(a, e)| (a - e).abs() < 0.0001)
        );
        assert!(!caches[to].accepts_event(&Ime::Disabled));
        assert!(!caches[to].accepts_event(&Ime::Enabled));
        assert_eq!(
            sync(&ui, &mut caches[to], coordinates[to], &mut text),
            [ImeUpdate::CursorArea(*actual)]
        );
        verify_edit(&ui);
    }

    let clear = Ime::Preedit(String::new(), None);
    assert!(caches[0].accepts_event(&clear));
    dispatch(&mut ui, ime_input(clear).unwrap());
    assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "alpha beta draft");
    assert_eq!(ui.tree.text_edit(node).unwrap().caret_utf16(), 0);
    let commit = Ime::Commit("中午".into());
    assert!(caches[0].accepts_event(&commit));
    assert!(dispatch(&mut ui, ime_input(commit).unwrap()).consumed);
    assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "中午 beta draft");
    assert!(ui.tree.marked_range_utf16(node).is_none());
}

#[test]
fn ime_commit_during_a_pending_transfer_survives_rollback() {
    use crate::dock::{Dockspace, HostWindowId, PresentationReceipt, SurfaceId};
    use winit::event::Ime;

    let mut dock = Dockspace::default();
    let source = HostWindowId::PRIMARY;
    let destination = HostWindowId(2);
    let surface = SurfaceId::ROOT;
    assert!(dock.register(surface, source));
    let (mut ui, mut text) = editor();
    let node = ui.root;
    let coordinates = SurfaceCoordinates::new([240, 60], 1.0, 1.0);
    let mut ime = ImeCache::default();
    ime.sync_for_window(ui.tree.ime_query(node, &mut text), coordinates, |_| {});
    assert!(ime.input_event(Ime::Enabled, false).is_none());
    let preedit = ime
        .input_event(Ime::Preedit("中".into(), None), false)
        .unwrap();
    assert!(surface_input(&mut ui, &preedit, |_| None).consumed);

    let ticket = dock.begin_presentation(surface, destination).unwrap();
    let transferring = dock.transferring_from(source, surface);
    assert!(transferring);
    let commit = ime
        .input_event(Ime::Commit("中文".into()), transferring)
        .unwrap();
    assert!(surface_input(&mut ui, &commit, |_| None).consumed);
    dock.acknowledge(ticket, PresentationReceipt::Dropped(destination))
        .unwrap();
    assert_eq!(dock.window(surface), Some(source));
    assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "alpha beta中文");
    assert!(ui.tree.marked_range_utf16(node).is_none());

    let ticket = dock.begin_presentation(surface, destination).unwrap();
    dock.acknowledge(ticket, PresentationReceipt::Presented(destination))
        .unwrap();
    ime.sync_for_window(None, coordinates, |_| {});
    assert!(
        ime.input_event(
            Ime::Commit("late".into()),
            dock.transferring_from(source, surface)
        )
        .is_none()
    );
    assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "alpha beta中文");
}

#[test]
fn native_clock_schedules_only_the_next_caret_change() {
    let (mut ui, _) = editor();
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
    let (mut ui, mut text) = editor();
    let mut point_for = |ui: &HostedSurface, index| {
        let rect = ui
            .tree
            .bounds_for_range_utf16(ui.root, Utf16Range::new(index, index), &mut text)
            .unwrap();
        [rect.x, rect.y + rect.height * 0.5]
    };
    let alpha = point_for(&ui, 1);
    let beta = point_for(&ui, 7);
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
