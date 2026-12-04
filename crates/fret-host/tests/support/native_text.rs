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
    assert!(sync(&mut cache, Some(query.clone()), 2.0).is_empty());

    let coordinates = SurfaceCoordinates::new([200, 100], 2.0, 1.0).with_policy(
        fret_core::UiScalePolicy::ContainAspect {
            reference: [100.0, 100.0],
        },
        fret_core::UiScaleSnap::Continuous,
    );
    let mut calls = Vec::new();
    cache.sync_for_window(Some(query), coordinates.mapping(), |call| calls.push(call));
    assert_eq!(calls, [CursorArea([28.0, 4.0, 0.5, 6.0])]);
}

#[test]
fn native_ime_fences_events_when_the_editor_changes_in_the_same_pane() {
    use crate::SurfaceId;
    use winit::event::Ime;

    let mut tree = UiTree::new();
    let first = tree.spawn(NodeKind::Box, NodeStyle::default());
    let second = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mapping = SurfaceCoordinates::new([240, 60], 1.0, 1.0).mapping();
    let mut cache = ImeCache::default();
    let sync = |cache: &mut ImeCache, node, x| {
        let mut updates = Vec::new();
        cache.sync_target(
            Some((SurfaceId::ROOT, tree.id(), node)),
            Some(ImeQuery {
                node,
                cursor_area: Rect::new(x, 8.0, 1.0, 12.0),
                purpose: ImePurpose::Normal,
                marked_range_utf16: None,
            }),
            mapping,
            |update| updates.push(update),
        );
        updates
    };
    let preedit = Ime::Preedit("中".into(), Some((0, 3)));
    let commit = Ime::Commit("中".into());

    assert_eq!(
        sync(&mut cache, first, 4.0),
        [
            ImeUpdate::Allowed(true),
            ImeUpdate::CursorArea([4.0, 8.0, 1.0, 12.0])
        ]
    );
    assert!(!cache.accepts_event(&Ime::Enabled));
    assert!(cache.accepts_event(&preedit));

    assert_eq!(
        sync(&mut cache, second, 4.0),
        [
            ImeUpdate::Allowed(false),
            ImeUpdate::Allowed(true),
            ImeUpdate::CursorArea([4.0, 8.0, 1.0, 12.0])
        ]
    );
    assert!(!cache.accepts_event(&preedit));
    assert!(!cache.accepts_event(&commit));
    assert!(!cache.accepts_event(&Ime::Disabled));
    assert!(!cache.accepts_event(&Ime::Enabled));
    assert!(cache.accepts_event(&preedit));
    assert!(sync(&mut cache, second, 4.0).is_empty());

    assert_eq!(
        sync(&mut cache, second, 12.0),
        [ImeUpdate::CursorArea([12.0, 8.0, 1.0, 12.0])]
    );
    assert!(sync(&mut cache, second, 12.0).is_empty());
    assert!(cache.accepts_event(&commit));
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

#[cfg(feature = "backend-cpu")]
impl crate::session::driver::Driver<()> {
    pub(in crate::session) fn native_dock_ime(
        events: &winit::event_loop::ActiveEventLoop,
        proxy: &winit::event_loop::EventLoopProxy<crate::session::HostEvent>,
    ) {
        use crate::session::{HostApp, HostCommand, driver::Driver};
        use crate::{HostWindowId, SurfaceId};
        use dockspace::model::{DockspaceLayout, DockspaceNode, ItemId};
        use fret_core::{
            CommitPolicy, PathId, UiScalePolicy, WriteBinding, behaviors::KeepLifecycle,
        };
        use winit::event::{Ime, WindowEvent};

        const PRIMARY: HostWindowId = HostWindowId::PRIMARY;
        const DOCUMENT: SurfaceId = SurfaceId::ROOT;
        const OTHER: SurfaceId = SurfaceId(2);

        struct App;
        impl HostApp for App {
            fn on_error(&mut self, window: HostWindowId, error: &str) {
                panic!("{window:?}: {error}");
            }
        }

        fn assert_cursor_area(driver: &mut Driver<App>) -> [f64; 4] {
            let window = &driver.session.windows[&PRIMARY];
            let pane = window.pane_placement.unwrap();
            let mapping = window.input_mapping();
            let ui = &driver.session.surfaces[&DOCUMENT].0;
            let local = ui
                .tree
                .ime_query(ui.root, &mut driver.session.text)
                .unwrap()
                .cursor_area;
            let physical = mapping
                .physical_rect(local.translated([pane.layout_bounds.x, pane.layout_bounds.y]));
            let expected = [physical.x, physical.y, physical.width, physical.height]
                .map(|value| f64::from(value) / f64::from(mapping.dpi()));
            let actual = window
                .ime
                .last_sent_ime_area
                .expect("native candidate area");
            for (sent, expected) in actual.into_iter().zip(expected) {
                assert!(
                    (sent - expected).abs() < 0.001,
                    "{actual:?} should match {expected}"
                );
            }
            actual
        }

        let (mut ui, _) = editor();
        let (node, tree_id) = (ui.root, ui.tree.id());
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
        let mut session = Driver::<App>::native_test_session(ui);
        session.config.ui_scale_policy = UiScalePolicy::ContainAspect {
            reference: [640.0, 360.0],
        };
        let text = session.text_cache_mut();
        assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
        assert!(
            text.register_font_bytes(include_bytes!(
                "../../../fret-wgpu/tests/fixtures/atlas_cjk.otf"
            )) > 0
        );
        assert!(session.add_tab(OTHER, editor().0, KeepLifecycle::Keep));
        session
            .set_dockspace(
                DockspaceLayout::single(DockspaceNode::tabs([
                    ItemId::new(DOCUMENT.0),
                    ItemId::new(OTHER.0),
                ]))
                .unwrap(),
            )
            .unwrap();
        let mut driver = Driver::open_native_test_window(session, App, events, proxy);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        if driver.session.windows[&PRIMARY].active != Some(DOCUMENT) {
            let pane = driver
                .session
                .dock
                .as_ref()
                .unwrap()
                .placement(DOCUMENT)
                .unwrap();
            driver.native_test_move(
                events,
                [pane.layout_bounds.x + 8.0, pane.layout_bounds.y + 8.0],
            );
            driver.native_test_button(events, winit::event::ElementState::Pressed);
            driver.native_test_button(events, winit::event::ElementState::Released);
        }
        driver.native_test_event(events, PRIMARY, WindowEvent::Focused(true));
        let ui = &mut driver.session.surfaces.get_mut(&DOCUMENT).unwrap().0;
        assert!(ui.tree.set_text_selection_utf16(node, [10, 10]));
        driver.native_test_event(events, PRIMARY, WindowEvent::Ime(Ime::Enabled));
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::Ime(Ime::Commit(" draft".into())),
        );
        let ui = &mut driver.session.surfaces.get_mut(&DOCUMENT).unwrap().0;
        assert!(ui.tree.set_text_selection_utf16(node, [5, 0]));
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::Ime(Ime::Preedit("中午".into(), Some((3, 6)))),
        );
        let before = driver.session.windows[&PRIMARY].pane_placement.unwrap();
        let old_area = assert_cursor_area(&mut driver);
        assert_eq!(
            driver.session.surfaces[&DOCUMENT]
                .0
                .tree
                .marked_range_utf16(node),
            Some(Utf16Range::new(0, 2))
        );

        driver.native_test_command(events, HostCommand::FloatPane(DOCUMENT));
        driver.native_test_command(
            events,
            HostCommand::Zoom {
                window: PRIMARY,
                factor: 0.75,
            },
        );
        assert!(
            driver
                .drop_native_dock_candidate(events)
                .contains(&DOCUMENT)
        );
        assert_eq!(
            driver.session.windows[&PRIMARY].pane_placement,
            Some(before)
        );
        assert_eq!(
            driver.session.windows[&PRIMARY].ime.last_sent_ime_area,
            Some(old_area)
        );

        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        let floating = driver.session.windows[&PRIMARY].pane_placement.unwrap();
        assert_ne!(floating.layout_bounds, before.layout_bounds);
        let ui = &driver.session.surfaces[&DOCUMENT].0;
        assert_eq!(ui.tree.id(), tree_id);
        assert_eq!(ui.tree.focused(), Some(node));
        assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "中午 beta draft");
        assert_eq!(
            ui.tree.selected_range_utf16(node),
            Some(Utf16Range::new(1, 2))
        );
        assert_eq!(
            ui.tree.marked_range_utf16(node),
            Some(Utf16Range::new(0, 2))
        );
        let floating_area = assert_cursor_area(&mut driver);
        assert_ne!(floating_area, old_area);

        driver.native_test_command(events, HostCommand::DockPane(DOCUMENT));
        assert!(
            driver
                .drop_native_dock_candidate(events)
                .contains(&DOCUMENT)
        );
        assert_eq!(
            driver.session.windows[&PRIMARY].ime.last_sent_ime_area,
            Some(floating_area)
        );
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::Ime(Ime::Commit("中文".into())),
        );
        let ui = &driver.session.surfaces[&DOCUMENT].0;
        assert_eq!(ui.tree.id(), tree_id);
        assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "中文 beta draft");
        assert!(ui.tree.marked_range_utf16(node).is_none());
        assert_eq!(
            driver.session.windows[&PRIMARY].pane_placement,
            Some(floating)
        );
        assert_cursor_area(&mut driver);
    }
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
